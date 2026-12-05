//! Bounded hardware audio send/return loopback bridge and round-trip impulse calibrator
//! (`M30 #3487` / `#2689`).
//!
//! # Purpose
//! Own explicit hardware endpoint identity admission (`HardwareAudioPortRef` /
//! `HardwareMidiPortRef` matched strictly by exact `port_id` and `channel_pair`, never
//! positional array index), separate graph-PDC vs. measured round-trip vs. live-monitoring
//! latency accounting, bounded preallocated `rtrb` SPSC loopback rings (`free_send`,
//! `to_hardware`, `from_hardware`, `free_return`, `retire_to_control`), linear de-click
//! transitions, full-queue priority `Stop` with deterministic `[u128; 16]` MIDI note-off
//! cleanup, off-callback reclamation, and a zero-allocation callback round-trip impulse
//! calibrator.
//!
//! # Real-Time & Ownership Contract
//! - Zero heap allocations, zero deallocations, zero locks, zero blocking waits, and zero
//!   `Box<HardwareAudioBlock>` drops on the audio callback or hardware I/O threads.
//! - Preallocated `Box<HardwareAudioBlock>` blocks circulate strictly across bounded SPSC
//!   rings (`free_send` <-> `to_hardware` for send blocks; `free_return` <-> `from_hardware`
//!   -> `retire_to_control` / `recycle_to_callback` for return blocks).
//! - Stale-generation return blocks arriving after disconnect, rate change, feedback-guard
//!   engagement, or `Stop` are fenced by monotonic generation, routed to `retire_to_control`
//!   (or `free_return` if control has not pumped yet), never mixed into audio, and never
//!   dropped on callback.
//! - Priority `Stop` is latched atomically and remains effective even when `to_hardware` is
//!   completely full; every active External Instrument note in `[u128; 16]` moves into
//!   `pending_note_offs` and drains deterministically without dropping notes.
//! - Final block reclamation happens strictly on the control thread after callback and
//!   hardware I/O quiescence (`retire_for_control` -> `HardwareLoopbackControl::reclaim`).
//!
//! # Does not own
//! Does not open native CoreAudio/CPAL hardware streams, persist project files, implement
//! device-parameter serialization (`hex-devices`), or own GPUI.

use hex_lattice_contract::{
    HardwareAudioPortRef, HardwareMidiPortRef, MAX_DEVICE_SAMPLE_RATE, MAX_HARDWARE_CHANNEL_PAIR,
    MAX_HARDWARE_LATENCY_MS, MIN_DEVICE_SAMPLE_RATE, hardware_latency_frames, hardware_ports_alias,
    is_supported_device_sample_rate, validate_hardware_port_id,
};
use rtrb::{Consumer, Producer, PushError, RingBuffer};
use std::fmt;
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering},
};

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

const SENTINEL_MIDI_MESSAGE: HardwareMidiMessage = HardwareMidiMessage::NoteOff {
    channel: 1,
    pitch: 0,
    velocity: 0,
    sample_offset: 0,
};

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
    const fn from_u8(raw: u8) -> Self {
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

/// Verified hardware endpoint admission bound exclusively by exact `port_id` and
/// `channel_pair`, never positional array index.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HardwareRouteAdmission {
    pub mode: HardwareRouteMode,
    pub send: Option<HardwareAudioPortRef>,
    pub return_port: HardwareAudioPortRef,
    pub midi_out: Option<HardwareMidiPortRef>,
    pub sample_rate: u32,
    pub feedback_guard_enabled: bool,
}

impl HardwareRouteAdmission {
    /// Admit an External Audio Effect send/return pair against discovered endpoints.
    ///
    /// Refuses unassigned ports, aliased send/return ports when `feedback_guard_enabled`
    /// is true, missing endpoints, out-of-range channel pairs, and sample-rate mismatches.
    /// Never falls back or rebinds silently by array index.
    pub fn admit_effect(
        send: &HardwareAudioPortRef,
        return_port: &HardwareAudioPortRef,
        session_sample_rate: u32,
        feedback_guard_enabled: bool,
        discovered: &[HardwareEndpointDescriptor],
    ) -> Result<Self, HardwareRouteError> {
        Self::admit_effect_split(
            send,
            return_port,
            session_sample_rate,
            feedback_guard_enabled,
            discovered,
            discovered,
        )
    }

    /// Admit an External Audio Effect send/return pair against separate discovered
    /// output and input endpoint lists.
    pub fn admit_effect_split(
        send: &HardwareAudioPortRef,
        return_port: &HardwareAudioPortRef,
        session_sample_rate: u32,
        feedback_guard_enabled: bool,
        discovered_outputs: &[HardwareEndpointDescriptor],
        discovered_inputs: &[HardwareEndpointDescriptor],
    ) -> Result<Self, HardwareRouteError> {
        if !is_supported_device_sample_rate(session_sample_rate) {
            return Err(HardwareRouteError::InvalidSampleRate(session_sample_rate));
        }
        send.validate()
            .map_err(|_| HardwareRouteError::InvalidPortRef { role: "send" })?;
        return_port
            .validate()
            .map_err(|_| HardwareRouteError::InvalidPortRef { role: "return" })?;

        if !send.is_assigned() {
            return Err(HardwareRouteError::UnassignedSendPort);
        }
        if !return_port.is_assigned() {
            return Err(HardwareRouteError::UnassignedReturnPort);
        }
        if feedback_guard_enabled && hardware_ports_alias(send, return_port) {
            return Err(HardwareRouteError::FeedbackGuardBlocked {
                port_id: send.port_id.clone(),
                channel_pair: send.channel_pair,
            });
        }

        validate_audio_endpoint("send", send, session_sample_rate, discovered_outputs)?;
        validate_audio_endpoint(
            "return",
            return_port,
            session_sample_rate,
            discovered_inputs,
        )?;

        Ok(Self {
            mode: HardwareRouteMode::ExternalAudioEffect,
            send: Some(send.clone()),
            return_port: return_port.clone(),
            midi_out: None,
            sample_rate: session_sample_rate,
            feedback_guard_enabled,
        })
    }

    /// Admit an External Instrument MIDI-out + hardware audio-return pair.
    ///
    /// When `discovered_midi_ports` is `Some`, the authored MIDI `port_id` must match an
    /// active discovered MIDI port ID verbatim.
    pub fn admit_instrument(
        midi_out: &HardwareMidiPortRef,
        audio_return: &HardwareAudioPortRef,
        session_sample_rate: u32,
        discovered_audio: &[HardwareEndpointDescriptor],
        discovered_midi_ports: Option<&[&str]>,
    ) -> Result<Self, HardwareRouteError> {
        if !is_supported_device_sample_rate(session_sample_rate) {
            return Err(HardwareRouteError::InvalidSampleRate(session_sample_rate));
        }
        midi_out
            .validate()
            .map_err(|_| HardwareRouteError::InvalidPortRef { role: "midi" })?;
        audio_return
            .validate()
            .map_err(|_| HardwareRouteError::InvalidPortRef { role: "return" })?;

        if !midi_out.is_assigned() {
            return Err(HardwareRouteError::UnassignedMidiPort);
        }
        if !audio_return.is_assigned() {
            return Err(HardwareRouteError::UnassignedReturnPort);
        }
        if let Some(midi_ports) = discovered_midi_ports
            && !midi_ports.iter().any(|&id| id == midi_out.port_id)
        {
            return Err(HardwareRouteError::EndpointMissing {
                role: "midi",
                port_id: midi_out.port_id.clone(),
            });
        }

        validate_audio_endpoint(
            "return",
            audio_return,
            session_sample_rate,
            discovered_audio,
        )?;

        Ok(Self {
            mode: HardwareRouteMode::ExternalInstrument,
            send: None,
            return_port: audio_return.clone(),
            midi_out: Some(midi_out.clone()),
            sample_rate: session_sample_rate,
            feedback_guard_enabled: false,
        })
    }

    /// Admit an authored [`HardwareRouteIdentity`] against discovered audio endpoints
    /// (and optional discovered MIDI port IDs for External Instrument mode).
    pub fn admit_identity(
        identity: &HardwareRouteIdentity,
        session_sample_rate: u32,
        discovered_audio: &[HardwareEndpointDescriptor],
        discovered_midi_ports: Option<&[&str]>,
    ) -> Result<Self, HardwareRouteError> {
        match identity.mode {
            HardwareRouteMode::ExternalAudioEffect => Self::admit_effect(
                &identity.send,
                &identity.return_port,
                session_sample_rate,
                identity.feedback_guard_enabled,
                discovered_audio,
            ),
            HardwareRouteMode::ExternalInstrument => Self::admit_instrument(
                &identity.midi_out,
                &identity.return_port,
                session_sample_rate,
                discovered_audio,
                discovered_midi_ports,
            ),
        }
    }
}

fn validate_audio_endpoint(
    role: &'static str,
    port: &HardwareAudioPortRef,
    session_sample_rate: u32,
    discovered: &[HardwareEndpointDescriptor],
) -> Result<(), HardwareRouteError> {
    let endpoint = discovered
        .iter()
        .find(|candidate| candidate.port_id == port.port_id)
        .ok_or_else(|| HardwareRouteError::EndpointMissing {
            role,
            port_id: port.port_id.clone(),
        })?;
    if port.channel_pair >= endpoint.stereo_pair_count {
        return Err(HardwareRouteError::ChannelPairOutOfRange {
            role,
            requested: port.channel_pair,
            available_pairs: endpoint.stereo_pair_count,
        });
    }
    if endpoint.sample_rate != session_sample_rate {
        return Err(HardwareRouteError::SampleRateMismatch {
            role,
            expected_hz: session_sample_rate,
            actual_hz: endpoint.sample_rate,
        });
    }
    Ok(())
}

/// Explicit separation of graph algorithmic PDC, measured hardware loopback delay,
/// physical live-monitoring latency, applied graph compensation, and signed residual.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HardwareLatencyAccounting {
    /// Algorithmic graph PDC latency in frames.
    pub algorithmic_pdc_frames: u32,
    /// Measured interface + outboard loopback round-trip delay in frames.
    pub measured_round_trip_frames: u32,
    /// Physical audio buffer + hardware I/O live monitoring delay in frames.
    pub live_monitoring_latency_frames: u32,
    /// Exact compensation applied to the audio graph when compensation is enabled.
    pub applied_compensation_frames: u32,
    /// Signed residual timing error (`measured_round_trip_frames as i32 - applied_compensation_frames as i32`).
    pub residual_timing_frames: i32,
}

impl HardwareLatencyAccounting {
    /// Construct validated latency accounting for a route at `sample_rate`.
    ///
    /// When `compensation_enabled` is true and `feedback_blocked` is false,
    /// `applied_compensation_frames` equals `measured_round_trip_frames` and
    /// `residual_timing_frames` is `0`.
    pub fn new(
        sample_rate: u32,
        algorithmic_pdc_frames: u32,
        measured_round_trip_frames: u32,
        live_monitoring_latency_frames: u32,
        compensation_enabled: bool,
        feedback_blocked: bool,
    ) -> Result<Self, HardwareRouteError> {
        let applied = if compensation_enabled && !feedback_blocked {
            measured_round_trip_frames
        } else {
            0
        };
        Self::with_explicit_compensation(
            sample_rate,
            algorithmic_pdc_frames,
            measured_round_trip_frames,
            live_monitoring_latency_frames,
            applied,
        )
    }

    /// Construct validated latency accounting with an explicit `applied_compensation_frames`
    /// (for comparing user-authored compensation against measured hardware round-trip).
    pub fn with_explicit_compensation(
        sample_rate: u32,
        algorithmic_pdc_frames: u32,
        measured_round_trip_frames: u32,
        live_monitoring_latency_frames: u32,
        applied_compensation_frames: u32,
    ) -> Result<Self, HardwareRouteError> {
        if !is_supported_device_sample_rate(sample_rate) {
            return Err(HardwareRouteError::InvalidSampleRate(sample_rate));
        }
        let max_hw_frames = hardware_latency_frames(MAX_HARDWARE_LATENCY_MS, sample_rate)
            .map_err(|_| HardwareRouteError::InvalidSampleRate(sample_rate))?;
        if measured_round_trip_frames > max_hw_frames {
            return Err(HardwareRouteError::InvalidLatencyFrames {
                requested: measured_round_trip_frames,
                max: max_hw_frames,
            });
        }
        if applied_compensation_frames > max_hw_frames {
            return Err(HardwareRouteError::InvalidLatencyFrames {
                requested: applied_compensation_frames,
                max: max_hw_frames,
            });
        }
        let diff = i64::from(measured_round_trip_frames) - i64::from(applied_compensation_frames);
        let residual_timing_frames =
            i32::try_from(diff).map_err(|_| HardwareRouteError::InvalidLatencyFrames {
                requested: measured_round_trip_frames,
                max: max_hw_frames,
            })?;
        Ok(Self {
            algorithmic_pdc_frames,
            measured_round_trip_frames,
            live_monitoring_latency_frames,
            applied_compensation_frames,
            residual_timing_frames,
        })
    }

    /// Total graph PDC latency (`algorithmic_pdc_frames + applied_compensation_frames`),
    /// explicitly distinct from [`Self::live_monitoring_latency_frames`].
    pub const fn total_graph_pdc_frames(&self) -> u32 {
        self.algorithmic_pdc_frames
            .saturating_add(self.applied_compensation_frames)
    }
}

/// Bounded MIDI message carried across hardware instrument blocks and cleanup drains.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HardwareMidiMessage {
    NoteOn {
        /// 1-based MIDI channel (`1..=16`).
        channel: u8,
        /// MIDI pitch (`0..=127`).
        pitch: u8,
        /// Velocity (`1..=127`; velocity `0` behaves as NoteOff per MIDI 1.0).
        velocity: u8,
        sample_offset: u32,
    },
    NoteOff {
        /// 1-based MIDI channel (`1..=16`).
        channel: u8,
        /// MIDI pitch (`0..=127`).
        pitch: u8,
        velocity: u8,
        sample_offset: u32,
    },
    ControlChange {
        channel: u8,
        controller: u8,
        value: u8,
        sample_offset: u32,
    },
    ProgramChange {
        channel: u8,
        program: u8,
        sample_offset: u32,
    },
}

/// Fixed-capacity inline MIDI event batch embedded inside [`HardwareAudioBlock`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HardwareMidiBatch {
    events: [HardwareMidiMessage; HARDWARE_LOOPBACK_MAX_MIDI_PER_BLOCK],
    len: usize,
}

impl Default for HardwareMidiBatch {
    fn default() -> Self {
        Self::new()
    }
}

impl HardwareMidiBatch {
    pub const fn new() -> Self {
        Self {
            events: [SENTINEL_MIDI_MESSAGE; HARDWARE_LOOPBACK_MAX_MIDI_PER_BLOCK],
            len: 0,
        }
    }

    pub const fn len(&self) -> usize {
        self.len
    }

    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn clear(&mut self) {
        self.len = 0;
    }

    pub fn push(&mut self, msg: HardwareMidiMessage) -> bool {
        if self.len >= HARDWARE_LOOPBACK_MAX_MIDI_PER_BLOCK {
            return false;
        }
        self.events[self.len] = msg;
        self.len += 1;
        true
    }

    pub fn as_slice(&self) -> &[HardwareMidiMessage] {
        &self.events[..self.len]
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BlockPool {
    Send,
    Return,
}

/// Preallocated fixed-size stereo + MIDI hardware loopback block circulated across
/// bounded `rtrb` SPSC rings without heap allocations or callback drops.
pub struct HardwareAudioBlock {
    pub generation: u64,
    pub sequence: u64,
    pub sample_rate: u32,
    pub frame_count: usize,
    pub left: [f32; HARDWARE_LOOPBACK_MAX_BLOCK_FRAMES],
    pub right: [f32; HARDWARE_LOOPBACK_MAX_BLOCK_FRAMES],
    pub midi: HardwareMidiBatch,
    pool: BlockPool,
    drop_counter: Option<Arc<AtomicUsize>>,
}

impl HardwareAudioBlock {
    fn new(pool: BlockPool, drop_counter: Option<Arc<AtomicUsize>>) -> Box<Self> {
        Box::new(Self {
            generation: 0,
            sequence: 0,
            sample_rate: 0,
            frame_count: 0,
            left: [0.0; HARDWARE_LOOPBACK_MAX_BLOCK_FRAMES],
            right: [0.0; HARDWARE_LOOPBACK_MAX_BLOCK_FRAMES],
            midi: HardwareMidiBatch::new(),
            pool,
            drop_counter,
        })
    }

    /// Borrow the active left-channel frames (`0..frame_count`).
    pub fn left_slice(&self) -> &[f32] {
        &self.left[..self.frame_count.min(HARDWARE_LOOPBACK_MAX_BLOCK_FRAMES)]
    }

    /// Borrow the active right-channel frames (`0..frame_count`).
    pub fn right_slice(&self) -> &[f32] {
        &self.right[..self.frame_count.min(HARDWARE_LOOPBACK_MAX_BLOCK_FRAMES)]
    }

    /// Mutably borrow the active left-channel frames (`0..frame_count`).
    pub fn left_mut(&mut self) -> &mut [f32] {
        let len = self.frame_count.min(HARDWARE_LOOPBACK_MAX_BLOCK_FRAMES);
        &mut self.left[..len]
    }

    /// Mutably borrow the active right-channel frames (`0..frame_count`).
    pub fn right_mut(&mut self) -> &mut [f32] {
        let len = self.frame_count.min(HARDWARE_LOOPBACK_MAX_BLOCK_FRAMES);
        &mut self.right[..len]
    }
}

impl Drop for HardwareAudioBlock {
    fn drop(&mut self) {
        if let Some(counter) = &self.drop_counter {
            counter.fetch_add(1, Ordering::AcqRel);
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

fn validate_gains(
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

struct HardwareLoopbackShared {
    desired_status: AtomicU8,
    active_status: AtomicU8,
    control_generation: AtomicU64,
    active_generation: AtomicU64,
    expected_sample_rate: AtomicU64,
    priority_stop: AtomicBool,
    blocks_sent: AtomicU64,
    blocks_received: AtomicU64,
    send_overruns: AtomicU64,
    return_underruns: AtomicU64,
    stale_blocks_discarded: AtomicU64,
    non_finite_return_samples: AtomicU64,
    priority_stops_handled: AtomicU64,
    note_offs_emitted: AtomicU64,
    malformed_midi_ignored: AtomicU64,
}

impl HardwareLoopbackShared {
    fn new(initial_status: HardwareRouteStatus, sample_rate: u32) -> Self {
        Self {
            desired_status: AtomicU8::new(initial_status as u8),
            active_status: AtomicU8::new(initial_status as u8),
            control_generation: AtomicU64::new(1),
            active_generation: AtomicU64::new(1),
            expected_sample_rate: AtomicU64::new(u64::from(sample_rate)),
            priority_stop: AtomicBool::new(false),
            blocks_sent: AtomicU64::new(0),
            blocks_received: AtomicU64::new(0),
            send_overruns: AtomicU64::new(0),
            return_underruns: AtomicU64::new(0),
            stale_blocks_discarded: AtomicU64::new(0),
            non_finite_return_samples: AtomicU64::new(0),
            priority_stops_handled: AtomicU64::new(0),
            note_offs_emitted: AtomicU64::new(0),
            malformed_midi_ignored: AtomicU64::new(0),
        }
    }

    fn snapshot(&self) -> HardwareLoopbackDiagnostics {
        HardwareLoopbackDiagnostics {
            active_generation: self.active_generation.load(Ordering::Acquire),
            status: HardwareRouteStatus::from_u8(self.active_status.load(Ordering::Acquire)),
            blocks_sent: self.blocks_sent.load(Ordering::Relaxed),
            blocks_received: self.blocks_received.load(Ordering::Relaxed),
            send_overruns: self.send_overruns.load(Ordering::Relaxed),
            return_underruns: self.return_underruns.load(Ordering::Relaxed),
            stale_blocks_discarded: self.stale_blocks_discarded.load(Ordering::Relaxed),
            non_finite_return_samples: self.non_finite_return_samples.load(Ordering::Relaxed),
            priority_stops_handled: self.priority_stops_handled.load(Ordering::Relaxed),
            note_offs_emitted: self.note_offs_emitted.load(Ordering::Relaxed),
            malformed_midi_ignored: self.malformed_midi_ignored.load(Ordering::Relaxed),
        }
    }
}

/// Constructed trio of control, audio-callback, and hardware I/O endpoints sharing one
/// bounded preallocated block pool.
pub struct HardwareLoopbackPair {
    control: HardwareLoopbackControl,
    callback: HardwareLoopbackCallback,
    device_io: HardwareLoopbackDeviceIo,
}

impl HardwareLoopbackPair {
    /// Allocate and wire a bounded hardware loopback bridge strictly on control.
    pub fn new(config: HardwareLoopbackConfig) -> Result<Self, HardwareRouteError> {
        Self::new_with_drop_counter(config, None)
    }

    /// Allocate and wire a bounded hardware loopback bridge with an optional block
    /// drop counter for off-callback reclamation verification.
    pub fn new_with_drop_counter(
        config: HardwareLoopbackConfig,
        drop_counter: Option<Arc<AtomicUsize>>,
    ) -> Result<Self, HardwareRouteError> {
        config.validate()?;
        let cap = config.slot_capacity;
        let (mut free_send_tx, free_send_rx) = RingBuffer::new(cap);
        let (to_hardware_tx, to_hardware_rx) = RingBuffer::new(cap);
        let (from_hardware_tx, from_hardware_rx) = RingBuffer::new(cap);
        let (mut free_return_tx, free_return_rx) = RingBuffer::new(cap);
        let (retire_to_control_tx, retire_from_callback_rx) = RingBuffer::new(cap * 2);
        let (recycle_to_callback_tx, recycle_from_control_rx) = RingBuffer::new(cap * 2);

        for _ in 0..cap {
            let _ = free_send_tx.push(HardwareAudioBlock::new(
                BlockPool::Send,
                drop_counter.clone(),
            ));
            let _ = free_return_tx.push(HardwareAudioBlock::new(
                BlockPool::Return,
                drop_counter.clone(),
            ));
        }

        let effective_initial = if config.identity.mode == HardwareRouteMode::ExternalAudioEffect
            && config.identity.feedback_guard_enabled
            && hardware_ports_alias(&config.identity.send, &config.identity.return_port)
        {
            HardwareRouteStatus::FeedbackBlocked
        } else {
            config.initial_status
        };

        let shared = Arc::new(HardwareLoopbackShared::new(
            effective_initial,
            config.sample_rate,
        ));

        let control = HardwareLoopbackControl {
            identity: config.identity.clone(),
            sample_rate: config.sample_rate,
            slot_capacity: cap,
            retire_from_callback: retire_from_callback_rx,
            recycle_to_callback: recycle_to_callback_tx,
            shared: Arc::clone(&shared),
        };

        let callback = HardwareLoopbackCallback {
            mode: config.identity.mode,
            sample_rate: config.sample_rate,
            max_block_frames: config.max_block_frames,
            slot_capacity: cap,
            send_gain: config.send_gain,
            return_gain: config.return_gain,
            dry_wet: config.dry_wet,
            status: effective_initial,
            generation: 1,
            last_seen_control_gen: 1,
            next_sequence: 1,
            wet_signal_engaged: false,
            last_wet_frame: [0.0, 0.0],
            declick_start_frame: [0.0, 0.0],
            declick_remaining: 0,
            fade_in_from_frame: [0.0, 0.0],
            fade_in_step: DECLICK_FRAMES,
            active_notes: [0u128; 16],
            pending_note_offs: [0u128; 16],
            free_send: free_send_rx,
            to_hardware: to_hardware_tx,
            from_hardware: from_hardware_rx,
            free_return: free_return_tx,
            retire_to_control: retire_to_control_tx,
            recycle_from_control: recycle_from_control_rx,
            shared: Arc::clone(&shared),
        };

        let device_io = HardwareLoopbackDeviceIo {
            free_send: free_send_tx,
            to_hardware: to_hardware_rx,
            from_hardware: from_hardware_tx,
            free_return: free_return_rx,
            shared,
        };

        Ok(Self {
            control,
            callback,
            device_io,
        })
    }

    /// Split into `(control, callback, device_io)` endpoints.
    pub fn split(
        self,
    ) -> (
        HardwareLoopbackControl,
        HardwareLoopbackCallback,
        HardwareLoopbackDeviceIo,
    ) {
        (self.control, self.callback, self.device_io)
    }
}

/// Control-thread owner for endpoint admission, disconnect/reconnect/rate-change
/// transitions, priority `Stop`, retirement recycling, and final block reclamation.
pub struct HardwareLoopbackControl {
    identity: HardwareRouteIdentity,
    sample_rate: u32,
    slot_capacity: usize,
    retire_from_callback: Consumer<Box<HardwareAudioBlock>>,
    recycle_to_callback: Producer<Box<HardwareAudioBlock>>,
    shared: Arc<HardwareLoopbackShared>,
}

impl HardwareLoopbackControl {
    /// Authored hardware route identity (always preserved across faults and disconnects).
    pub fn identity(&self) -> &HardwareRouteIdentity {
        &self.identity
    }

    /// Expected session sample rate currently configured on control.
    pub const fn expected_sample_rate(&self) -> u32 {
        self.sample_rate
    }

    /// Preallocated slot capacity per direction (`2 * slot_capacity` total blocks).
    pub const fn slot_capacity(&self) -> usize {
        self.slot_capacity
    }

    /// Current control-desired lifecycle status.
    pub fn desired_status(&self) -> HardwareRouteStatus {
        HardwareRouteStatus::from_u8(self.shared.desired_status.load(Ordering::Acquire))
    }

    /// Last callback-observed lifecycle status.
    pub fn observed_status(&self) -> HardwareRouteStatus {
        HardwareRouteStatus::from_u8(self.shared.active_status.load(Ordering::Acquire))
    }

    /// Lock-free diagnostic snapshot.
    pub fn diagnostics(&self) -> HardwareLoopbackDiagnostics {
        self.shared.snapshot()
    }

    fn bump_control_generation(&self) -> Result<u64, HardwareRouteError> {
        let prev = self
            .shared
            .control_generation
            .fetch_add(1, Ordering::AcqRel);
        prev.checked_add(1)
            .ok_or(HardwareRouteError::GenerationExhausted)
    }

    /// Re-evaluate the preserved saved route identity against active discovered audio
    /// endpoints (and optional MIDI port IDs for External Instrument mode).
    ///
    /// On success, transitions atomically to [`HardwareRouteStatus::Active`] and advances
    /// the control generation. On refusal, preserves [`Self::identity`] untouched and
    /// transitions to the exact failure status (`FeedbackBlocked`, `RateMismatch`,
    /// `Disconnected`, or `Unavailable`).
    pub fn evaluate_endpoints(
        &mut self,
        session_sample_rate: u32,
        discovered_audio: &[HardwareEndpointDescriptor],
        discovered_midi_ports: Option<&[&str]>,
    ) -> Result<HardwareRouteAdmission, HardwareRouteError> {
        match HardwareRouteAdmission::admit_identity(
            &self.identity,
            session_sample_rate,
            discovered_audio,
            discovered_midi_ports,
        ) {
            Ok(admission) => {
                self.sample_rate = session_sample_rate;
                self.shared
                    .expected_sample_rate
                    .store(u64::from(session_sample_rate), Ordering::Release);
                self.shared.priority_stop.store(false, Ordering::Release);
                self.shared
                    .desired_status
                    .store(HardwareRouteStatus::Active as u8, Ordering::Release);
                let _ = self.bump_control_generation();
                Ok(admission)
            }
            Err(error) => {
                let failure_status = match &error {
                    HardwareRouteError::FeedbackGuardBlocked { .. } => {
                        HardwareRouteStatus::FeedbackBlocked
                    }
                    HardwareRouteError::SampleRateMismatch { .. } => {
                        HardwareRouteStatus::RateMismatch
                    }
                    HardwareRouteError::EndpointMissing { .. }
                    | HardwareRouteError::ChannelPairOutOfRange { .. } => {
                        HardwareRouteStatus::Disconnected
                    }
                    _ => HardwareRouteStatus::Unavailable,
                };
                self.shared
                    .desired_status
                    .store(failure_status as u8, Ordering::Release);
                let _ = self.bump_control_generation();
                Err(error)
            }
        }
    }

    /// Immediately mark the hardware endpoint disconnected while preserving saved port IDs.
    pub fn notify_disconnected(&mut self) {
        self.shared
            .desired_status
            .store(HardwareRouteStatus::Disconnected as u8, Ordering::Release);
        let _ = self.bump_control_generation();
    }

    /// Notify a session sample-rate change and re-verify the preserved hardware route.
    pub fn notify_rate_changed(
        &mut self,
        new_session_rate: u32,
        discovered_audio: &[HardwareEndpointDescriptor],
        discovered_midi_ports: Option<&[&str]>,
    ) -> Result<HardwareRouteAdmission, HardwareRouteError> {
        self.evaluate_endpoints(new_session_rate, discovered_audio, discovered_midi_ports)
    }

    /// Update the feedback-guard policy and re-verify the preserved hardware route.
    pub fn set_feedback_guard(
        &mut self,
        enabled: bool,
        session_sample_rate: u32,
        discovered_audio: &[HardwareEndpointDescriptor],
    ) -> Result<HardwareRouteAdmission, HardwareRouteError> {
        self.identity.feedback_guard_enabled = enabled;
        self.evaluate_endpoints(session_sample_rate, discovered_audio, None)
    }

    /// Latch priority `Stop` atomically. Always succeeds even when `to_hardware` is full.
    pub fn request_stop(&self) {
        self.shared
            .desired_status
            .store(HardwareRouteStatus::Stopped as u8, Ordering::Release);
        self.shared.priority_stop.store(true, Ordering::Release);
    }

    /// Re-admit and resume playback cleanly after `Stop` or disconnect.
    pub fn reconnect(
        &mut self,
        session_sample_rate: u32,
        discovered_audio: &[HardwareEndpointDescriptor],
        discovered_midi_ports: Option<&[&str]>,
    ) -> Result<HardwareRouteAdmission, HardwareRouteError> {
        self.evaluate_endpoints(session_sample_rate, discovered_audio, discovered_midi_ports)
    }

    /// Pump stale return blocks out of `retire_to_control` and recycle them back to the
    /// callback's `free_return` pool so long-running sessions never starve return slots.
    pub fn pump_retired_to_callback(&mut self) -> usize {
        let mut recycled = 0usize;
        while !self.recycle_to_callback.is_full() {
            let Ok(block) = self.retire_from_callback.pop() else {
                break;
            };
            if self.recycle_to_callback.push(block).is_ok() {
                recycled += 1;
            } else {
                break;
            }
        }
        recycled
    }

    /// Drain every bounded ring and reclaim 100% of owned preallocated blocks strictly on
    /// the control thread after callback and hardware I/O quiescence.
    pub fn reclaim(
        mut self,
        mut retired_callback: RetiredLoopbackCallback,
        mut retired_device: RetiredLoopbackDeviceIo,
    ) -> HardwareRetirementReport {
        let mut reclaimed_send_blocks = 0usize;
        let mut reclaimed_return_blocks = 0usize;

        let mut count_and_drop = |block: Box<HardwareAudioBlock>| {
            match block.pool {
                BlockPool::Send => reclaimed_send_blocks += 1,
                BlockPool::Return => reclaimed_return_blocks += 1,
            }
            drop(block);
        };

        while let Ok(block) = retired_callback.inner.free_send.pop() {
            count_and_drop(block);
        }
        while let Ok(block) = retired_device.inner.to_hardware.pop() {
            count_and_drop(block);
        }
        while let Ok(block) = retired_callback.inner.from_hardware.pop() {
            count_and_drop(block);
        }
        while let Ok(block) = retired_device.inner.free_return.pop() {
            count_and_drop(block);
        }
        while let Ok(block) = self.retire_from_callback.pop() {
            count_and_drop(block);
        }
        while let Ok(block) = retired_callback.inner.recycle_from_control.pop() {
            count_and_drop(block);
        }

        drop(retired_callback);
        drop(retired_device);
        drop(self);

        HardwareRetirementReport {
            reclaimed_send_blocks,
            reclaimed_return_blocks,
            total_reclaimed_blocks: reclaimed_send_blocks + reclaimed_return_blocks,
        }
    }
}

/// Callback ownership wrapper transferred to control without dropping any blocks.
pub struct RetiredLoopbackCallback {
    inner: HardwareLoopbackCallback,
}

/// Hardware I/O ownership wrapper transferred to control without dropping any blocks.
pub struct RetiredLoopbackDeviceIo {
    inner: HardwareLoopbackDeviceIo,
}

/// Real-time audio-callback half of the bounded hardware loopback bridge.
///
/// Performs zero heap allocations, zero frees, zero locks, and zero `HardwareAudioBlock`
/// drops across every lifecycle path.
pub struct HardwareLoopbackCallback {
    mode: HardwareRouteMode,
    sample_rate: u32,
    max_block_frames: usize,
    slot_capacity: usize,
    send_gain: f32,
    return_gain: f32,
    dry_wet: f32,
    status: HardwareRouteStatus,
    generation: u64,
    last_seen_control_gen: u64,
    next_sequence: u64,
    wet_signal_engaged: bool,
    last_wet_frame: [f32; 2],
    declick_start_frame: [f32; 2],
    declick_remaining: usize,
    fade_in_from_frame: [f32; 2],
    fade_in_step: usize,
    active_notes: [u128; 16],
    pending_note_offs: [u128; 16],
    free_send: Consumer<Box<HardwareAudioBlock>>,
    to_hardware: Producer<Box<HardwareAudioBlock>>,
    from_hardware: Consumer<Box<HardwareAudioBlock>>,
    free_return: Producer<Box<HardwareAudioBlock>>,
    retire_to_control: Producer<Box<HardwareAudioBlock>>,
    recycle_from_control: Consumer<Box<HardwareAudioBlock>>,
    shared: Arc<HardwareLoopbackShared>,
}

impl HardwareLoopbackCallback {
    /// Current callback-side lifecycle status.
    pub const fn status(&self) -> HardwareRouteStatus {
        self.status
    }

    /// Active monotonic generation counter.
    pub const fn active_generation(&self) -> u64 {
        self.generation
    }

    /// Total active held MIDI notes across all 16 channels × 128 pitches.
    pub fn active_note_count(&self) -> usize {
        self.active_notes
            .iter()
            .map(|mask| mask.count_ones() as usize)
            .sum()
    }

    /// Total terminal Note-Off messages still pending cleanup across all 16 channels.
    pub fn pending_note_off_count(&self) -> usize {
        self.pending_note_offs
            .iter()
            .map(|mask| mask.count_ones() as usize)
            .sum()
    }

    /// True if `(channel, pitch)` (`channel` in `1..=16`, `pitch` in `0..=127`) is held.
    pub const fn has_active_note(&self, channel: u8, pitch: u8) -> bool {
        if channel < 1 || channel > 16 || pitch > 127 {
            return false;
        }
        (self.active_notes[(channel - 1) as usize] & (1u128 << pitch)) != 0
    }

    /// True while either fade-out de-click or fade-in crossfade is active.
    pub const fn is_declicking(&self) -> bool {
        self.declick_remaining > 0 || self.fade_in_step < DECLICK_FRAMES
    }

    /// Update linear send/return gains and dry/wet mix without allocation.
    pub fn set_gains(
        &mut self,
        send_gain: f32,
        return_gain: f32,
        dry_wet: f32,
    ) -> Result<(), HardwareRouteError> {
        validate_gains(send_gain, return_gain, dry_wet)?;
        self.send_gain = send_gain;
        self.return_gain = return_gain;
        self.dry_wet = dry_wet;
        Ok(())
    }

    /// Transfer callback ownership back to control without dropping any preallocated blocks.
    pub fn retire_for_control(self) -> RetiredLoopbackCallback {
        RetiredLoopbackCallback { inner: self }
    }

    /// Drain deterministic terminal Note-Off messages from `pending_note_offs` into `out`
    /// in ascending `(channel, pitch)` order. Only bits actually written to `out` are
    /// cleared, so no note-off is ever lost even if `out` is smaller than pending notes.
    pub fn drain_pending_note_offs(&mut self, out: &mut [HardwareMidiMessage]) -> usize {
        let mut written = 0usize;
        for (ch_idx, mask_slot) in self.pending_note_offs.iter_mut().enumerate() {
            let mut mask = *mask_slot;
            while mask != 0 && written < out.len() {
                let pitch = mask.trailing_zeros() as u8;
                out[written] = HardwareMidiMessage::NoteOff {
                    channel: (ch_idx as u8) + 1,
                    pitch,
                    velocity: 0,
                    sample_offset: 0,
                };
                written += 1;
                mask &= mask - 1;
            }
            *mask_slot = mask;
            if written >= out.len() {
                break;
            }
        }
        if written > 0 {
            self.shared
                .note_offs_emitted
                .fetch_add(written as u64, Ordering::Relaxed);
        }
        written
    }

    /// Trigger an immediate callback-side priority stop (identical semantics to control
    /// `request_stop`), latching all sounding notes into `pending_note_offs`, advancing
    /// generation, starting de-click fade-out, and draining cleanup Note-Offs into `out`.
    pub fn trigger_stop(&mut self, out_midi_cleanup: &mut [HardwareMidiMessage]) -> usize {
        self.engage_stop();
        self.drain_pending_note_offs(out_midi_cleanup)
    }

    fn bump_generation(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        if self.generation == 0 {
            self.generation = 1;
        }
        self.shared
            .active_generation
            .store(self.generation, Ordering::Release);
    }

    fn latch_all_active_notes_for_cleanup(&mut self) {
        for ch in 0..16 {
            self.pending_note_offs[ch] |= self.active_notes[ch];
            self.active_notes[ch] = 0;
        }
    }

    fn start_fade_out(&mut self) {
        self.fade_in_step = DECLICK_FRAMES;
        if self.last_wet_frame[0] != 0.0 || self.last_wet_frame[1] != 0.0 {
            self.declick_start_frame = self.last_wet_frame;
            self.declick_remaining = DECLICK_FRAMES;
        } else {
            self.declick_start_frame = [0.0, 0.0];
            self.declick_remaining = 0;
        }
    }

    fn start_fade_in(&mut self) {
        self.declick_remaining = 0;
        self.fade_in_from_frame = self.last_wet_frame;
        self.fade_in_step = 0;
    }

    fn engage_stop(&mut self) {
        let was_engaged = self.wet_signal_engaged;
        self.status = HardwareRouteStatus::Stopped;
        self.shared
            .active_status
            .store(HardwareRouteStatus::Stopped as u8, Ordering::Release);
        self.bump_generation();
        self.latch_all_active_notes_for_cleanup();
        self.wet_signal_engaged = false;
        if was_engaged || self.last_wet_frame != [0.0, 0.0] {
            self.start_fade_out();
        }
        self.shared
            .priority_stops_handled
            .fetch_add(1, Ordering::Relaxed);
    }

    fn reclaim_recycled_return_blocks(&mut self) {
        let limit = self.slot_capacity * 2;
        for _ in 0..limit {
            let Ok(block) = self.recycle_from_control.pop() else {
                break;
            };
            match block.pool {
                BlockPool::Return => {
                    if let Err(PushError::Full(block)) = self.free_return.push(block) {
                        let _ = self.retire_to_control.push(block);
                    }
                }
                BlockPool::Send => {
                    let _ = self.retire_to_control.push(block);
                }
            }
        }
    }

    fn route_stale_return_block(&mut self, block: Box<HardwareAudioBlock>) {
        self.shared
            .stale_blocks_discarded
            .fetch_add(1, Ordering::Relaxed);
        if let Err(PushError::Full(block)) = self.retire_to_control.push(block) {
            // Never drop a Box<HardwareAudioBlock> on the audio callback thread.
            let _ = self.free_return.push(block);
        }
    }

    fn sync_control_state(&mut self) -> bool {
        let priority_stop = self.shared.priority_stop.swap(false, Ordering::AcqRel);
        let ctrl_gen = self.shared.control_generation.load(Ordering::Acquire);
        let desired =
            HardwareRouteStatus::from_u8(self.shared.desired_status.load(Ordering::Acquire));
        let expected_rate = self.shared.expected_sample_rate.load(Ordering::Acquire) as u32;
        if is_supported_device_sample_rate(expected_rate) {
            self.sample_rate = expected_rate;
        }

        if priority_stop {
            self.last_seen_control_gen = ctrl_gen;
            self.engage_stop();
            return true;
        }

        if ctrl_gen != self.last_seen_control_gen || desired != self.status {
            let was_active = self.status == HardwareRouteStatus::Active;
            self.last_seen_control_gen = ctrl_gen;
            self.status = desired;
            self.shared
                .active_status
                .store(desired as u8, Ordering::Release);
            self.bump_generation();

            if desired != HardwareRouteStatus::Active {
                self.latch_all_active_notes_for_cleanup();
                self.wet_signal_engaged = false;
                if was_active || self.last_wet_frame != [0.0, 0.0] {
                    self.start_fade_out();
                }
            } else if !was_active {
                self.wet_signal_engaged = false;
            }
        }
        false
    }

    fn pop_fresh_return_block(&mut self) -> (Option<Box<HardwareAudioBlock>>, usize) {
        let mut stale_count = 0usize;
        for _ in 0..self.slot_capacity {
            let Ok(block) = self.from_hardware.pop() else {
                break;
            };
            if self.status != HardwareRouteStatus::Active || block.generation != self.generation {
                self.route_stale_return_block(block);
                stale_count += 1;
            } else {
                return (Some(block), stale_count);
            }
        }
        (None, stale_count)
    }

    #[inline]
    fn next_fade_out_wet_frame(&mut self) -> [f32; 2] {
        if self.declick_remaining == 0 {
            self.last_wet_frame = [0.0, 0.0];
            return [0.0, 0.0];
        }
        self.declick_remaining -= 1;
        let gain = (self.declick_remaining as f32) / (DECLICK_FRAMES as f32);
        let wet = [
            self.declick_start_frame[0] * gain,
            self.declick_start_frame[1] * gain,
        ];
        self.last_wet_frame = wet;
        wet
    }

    #[inline]
    fn apply_fade_in(&mut self, raw_wet: [f32; 2]) -> [f32; 2] {
        if self.fade_in_step >= DECLICK_FRAMES {
            self.last_wet_frame = raw_wet;
            return raw_wet;
        }
        self.fade_in_step += 1;
        let alpha = (self.fade_in_step as f32) / (DECLICK_FRAMES as f32);
        let wet = [
            self.fade_in_from_frame[0] * (1.0 - alpha) + raw_wet[0] * alpha,
            self.fade_in_from_frame[1] * (1.0 - alpha) + raw_wet[1] * alpha,
        ];
        self.last_wet_frame = wet;
        wet
    }

    #[inline]
    fn sanitize_return(&self, sample: f32) -> f32 {
        if sample.is_finite() {
            sample
        } else {
            self.shared
                .non_finite_return_samples
                .fetch_add(1, Ordering::Relaxed);
            0.0
        }
    }

    /// Process one External Audio Effect block:
    /// - When active, pushes `in * send_gain` to `to_hardware`, pops a current-generation
    ///   return block from `from_hardware` (fencing stale blocks to `retire_to_control`),
    ///   scales return by `return_gain`, and mixes `dry * (1 - dry_wet) + wet * dry_wet`.
    /// - Across connect, disconnect, stop, underrun, rate-mismatch, and feedback-guard
    ///   transitions, applies a bounded linear de-click fade (`DECLICK_FRAMES = 32`).
    pub fn process_effect_block(
        &mut self,
        in_left: &[f32],
        in_right: &[f32],
        out_left: &mut [f32],
        out_right: &mut [f32],
    ) -> HardwareBlockOutcome {
        let _rt_guard = hex_lattice_contract::enter_realtime_callback();
        let frames = in_left
            .len()
            .min(in_right.len())
            .min(out_left.len())
            .min(out_right.len())
            .min(self.max_block_frames);

        self.reclaim_recycled_return_blocks();
        let priority_stop_handled = self.sync_control_state();

        let mut sent_to_hardware = false;
        if self.status == HardwareRouteStatus::Active && frames > 0 {
            if let Ok(mut send_block) = self.free_send.pop() {
                send_block.generation = self.generation;
                send_block.sequence = self.next_sequence;
                self.next_sequence = self.next_sequence.wrapping_add(1);
                send_block.sample_rate = self.sample_rate;
                send_block.frame_count = frames;
                send_block.midi.clear();
                for i in 0..frames {
                    let sl = sanitize_finite(in_left[i]) * self.send_gain;
                    let sr = sanitize_finite(in_right[i]) * self.send_gain;
                    send_block.left[i] = sanitize_finite(sl);
                    send_block.right[i] = sanitize_finite(sr);
                }
                match self.to_hardware.push(send_block) {
                    Ok(()) => {
                        sent_to_hardware = true;
                        self.shared.blocks_sent.fetch_add(1, Ordering::Relaxed);
                    }
                    Err(PushError::Full(block)) => {
                        let _ = self.retire_to_control.push(block);
                        self.shared.send_overruns.fetch_add(1, Ordering::Relaxed);
                    }
                }
            } else {
                self.shared.send_overruns.fetch_add(1, Ordering::Relaxed);
            }
        }

        let (fresh_return, stale_discarded_in_block) = self.pop_fresh_return_block();
        let wet_mix = self.dry_wet;
        let dry_mix = 1.0 - wet_mix;
        let mut received_from_hardware = false;
        let mut declick_active = false;

        if self.status == HardwareRouteStatus::Active {
            if let Some(return_block) = fresh_return {
                received_from_hardware = true;
                self.shared.blocks_received.fetch_add(1, Ordering::Relaxed);
                if !self.wet_signal_engaged {
                    self.start_fade_in();
                    self.wet_signal_engaged = true;
                }
                let ret_frames = return_block.frame_count.min(frames);
                for i in 0..frames {
                    let dry_l = sanitize_finite(in_left[i]);
                    let dry_r = sanitize_finite(in_right[i]);
                    let raw_wet = if i < ret_frames {
                        [
                            sanitize_finite(
                                self.sanitize_return(return_block.left[i]) * self.return_gain,
                            ),
                            sanitize_finite(
                                self.sanitize_return(return_block.right[i]) * self.return_gain,
                            ),
                        ]
                    } else {
                        [0.0, 0.0]
                    };
                    if self.fade_in_step < DECLICK_FRAMES {
                        declick_active = true;
                    }
                    let wet = self.apply_fade_in(raw_wet);
                    out_left[i] = sanitize_finite(dry_l * dry_mix + wet[0] * wet_mix);
                    out_right[i] = sanitize_finite(dry_r * dry_mix + wet[1] * wet_mix);
                }
                if let Err(PushError::Full(block)) = self.free_return.push(return_block) {
                    let _ = self.retire_to_control.push(block);
                }
            } else {
                self.shared.return_underruns.fetch_add(1, Ordering::Relaxed);
                if self.wet_signal_engaged {
                    self.wet_signal_engaged = false;
                    self.start_fade_out();
                }
                for i in 0..frames {
                    let dry_l = sanitize_finite(in_left[i]);
                    let dry_r = sanitize_finite(in_right[i]);
                    if self.declick_remaining > 0 {
                        declick_active = true;
                    }
                    let wet = self.next_fade_out_wet_frame();
                    out_left[i] = sanitize_finite(dry_l * dry_mix + wet[0] * wet_mix);
                    out_right[i] = sanitize_finite(dry_r * dry_mix + wet[1] * wet_mix);
                }
            }
        } else {
            if self.wet_signal_engaged {
                self.wet_signal_engaged = false;
                self.start_fade_out();
            }
            for i in 0..frames {
                let dry_l = sanitize_finite(in_left[i]);
                let dry_r = sanitize_finite(in_right[i]);
                if self.declick_remaining > 0 {
                    declick_active = true;
                }
                let wet = self.next_fade_out_wet_frame();
                out_left[i] = sanitize_finite(dry_l * dry_mix + wet[0] * wet_mix);
                out_right[i] = sanitize_finite(dry_r * dry_mix + wet[1] * wet_mix);
            }
        }

        HardwareBlockOutcome {
            generation: self.generation,
            status: self.status,
            frame_count: frames,
            sent_to_hardware,
            received_from_hardware,
            declick_active,
            stale_discarded_in_block,
            priority_stop_handled,
            note_offs_emitted: 0,
            remaining_pending_note_offs: self.pending_note_off_count(),
        }
    }

    fn apply_midi_message_tracking(&mut self, msg: HardwareMidiMessage) -> bool {
        match msg {
            HardwareMidiMessage::NoteOn {
                channel,
                pitch,
                velocity,
                ..
            } => {
                if !(1..=16).contains(&channel) || pitch > 127 || velocity > 127 {
                    self.shared
                        .malformed_midi_ignored
                        .fetch_add(1, Ordering::Relaxed);
                    return false;
                }
                let ch = (channel - 1) as usize;
                let bit = 1u128 << pitch;
                if velocity == 0 {
                    self.active_notes[ch] &= !bit;
                } else {
                    self.active_notes[ch] |= bit;
                    self.pending_note_offs[ch] &= !bit;
                }
                true
            }
            HardwareMidiMessage::NoteOff {
                channel,
                pitch,
                velocity,
                ..
            } => {
                if !(1..=16).contains(&channel) || pitch > 127 || velocity > 127 {
                    self.shared
                        .malformed_midi_ignored
                        .fetch_add(1, Ordering::Relaxed);
                    return false;
                }
                let ch = (channel - 1) as usize;
                self.active_notes[ch] &= !(1u128 << pitch);
                true
            }
            HardwareMidiMessage::ControlChange {
                channel,
                controller,
                value,
                ..
            } => {
                if !(1..=16).contains(&channel) || controller > 127 || value > 127 {
                    self.shared
                        .malformed_midi_ignored
                        .fetch_add(1, Ordering::Relaxed);
                    return false;
                }
                true
            }
            HardwareMidiMessage::ProgramChange {
                channel, program, ..
            } => {
                if !(1..=16).contains(&channel) || program > 127 {
                    self.shared
                        .malformed_midi_ignored
                        .fetch_add(1, Ordering::Relaxed);
                    return false;
                }
                true
            }
        }
    }

    /// Process one External Instrument block:
    /// - Tracks every sounding note in `[u128; 16]` (16 channels × 128 notes).
    /// - On `Stop` or disconnect (even when `to_hardware` is full), latches every active
    ///   note into `pending_note_offs` and drains deterministic terminal Note-Offs into
    ///   `out_midi_cleanup`.
    /// - Renders scaled hardware audio return (`return_gain`) or de-clicked silence when
    ///   unavailable/underrun.
    pub fn process_instrument_block(
        &mut self,
        in_midi: &[HardwareMidiMessage],
        out_left: &mut [f32],
        out_right: &mut [f32],
        out_midi_cleanup: &mut [HardwareMidiMessage],
    ) -> HardwareBlockOutcome {
        let _rt_guard = hex_lattice_contract::enter_realtime_callback();
        let frames = out_left
            .len()
            .min(out_right.len())
            .min(self.max_block_frames);

        self.reclaim_recycled_return_blocks();
        let priority_stop_handled = self.sync_control_state();

        let mut sent_to_hardware = false;
        if self.status == HardwareRouteStatus::Active {
            let mut maybe_send_block = self.free_send.pop().ok();
            if let Some(send_block) = maybe_send_block.as_mut() {
                send_block.generation = self.generation;
                send_block.sequence = self.next_sequence;
                self.next_sequence = self.next_sequence.wrapping_add(1);
                send_block.sample_rate = self.sample_rate;
                send_block.frame_count = frames;
                send_block.midi.clear();
                send_block.left[..frames].fill(0.0);
                send_block.right[..frames].fill(0.0);
            }

            for &msg in in_midi {
                if self.apply_midi_message_tracking(msg)
                    && let Some(send_block) = maybe_send_block.as_mut()
                {
                    let _ = send_block.midi.push(msg);
                }
            }

            if let Some(send_block) = maybe_send_block {
                match self.to_hardware.push(send_block) {
                    Ok(()) => {
                        sent_to_hardware = true;
                        self.shared.blocks_sent.fetch_add(1, Ordering::Relaxed);
                    }
                    Err(PushError::Full(block)) => {
                        let _ = self.retire_to_control.push(block);
                        self.shared.send_overruns.fetch_add(1, Ordering::Relaxed);
                    }
                }
            } else {
                self.shared.send_overruns.fetch_add(1, Ordering::Relaxed);
            }
        }

        let note_offs_emitted = self.drain_pending_note_offs(out_midi_cleanup);
        let (fresh_return, stale_discarded_in_block) = self.pop_fresh_return_block();
        let mut received_from_hardware = false;
        let mut declick_active = false;

        if self.status == HardwareRouteStatus::Active {
            if let Some(return_block) = fresh_return {
                received_from_hardware = true;
                self.shared.blocks_received.fetch_add(1, Ordering::Relaxed);
                if !self.wet_signal_engaged {
                    self.start_fade_in();
                    self.wet_signal_engaged = true;
                }
                let ret_frames = return_block.frame_count.min(frames);
                for i in 0..frames {
                    let raw_wet = if i < ret_frames {
                        [
                            sanitize_finite(
                                self.sanitize_return(return_block.left[i]) * self.return_gain,
                            ),
                            sanitize_finite(
                                self.sanitize_return(return_block.right[i]) * self.return_gain,
                            ),
                        ]
                    } else {
                        [0.0, 0.0]
                    };
                    if self.fade_in_step < DECLICK_FRAMES {
                        declick_active = true;
                    }
                    let wet = self.apply_fade_in(raw_wet);
                    out_left[i] = sanitize_finite(wet[0]);
                    out_right[i] = sanitize_finite(wet[1]);
                }
                if let Err(PushError::Full(block)) = self.free_return.push(return_block) {
                    let _ = self.retire_to_control.push(block);
                }
            } else {
                self.shared.return_underruns.fetch_add(1, Ordering::Relaxed);
                if self.wet_signal_engaged {
                    self.wet_signal_engaged = false;
                    self.start_fade_out();
                }
                for i in 0..frames {
                    if self.declick_remaining > 0 {
                        declick_active = true;
                    }
                    let wet = self.next_fade_out_wet_frame();
                    out_left[i] = sanitize_finite(wet[0]);
                    out_right[i] = sanitize_finite(wet[1]);
                }
            }
        } else {
            if self.wet_signal_engaged {
                self.wet_signal_engaged = false;
                self.start_fade_out();
            }
            for i in 0..frames {
                if self.declick_remaining > 0 {
                    declick_active = true;
                }
                let wet = self.next_fade_out_wet_frame();
                out_left[i] = sanitize_finite(wet[0]);
                out_right[i] = sanitize_finite(wet[1]);
            }
        }

        HardwareBlockOutcome {
            generation: self.generation,
            status: self.status,
            frame_count: frames,
            sent_to_hardware,
            received_from_hardware,
            declick_active,
            stale_discarded_in_block,
            priority_stop_handled,
            note_offs_emitted,
            remaining_pending_note_offs: self.pending_note_off_count(),
        }
    }

    /// Exchange pre-scaled stereo frames (`[f32; 2]`) with the loopback bridge without
    /// duplicating gain/mix math — designed for zero-allocation composition with
    /// `hex_devices::external_audio_effect::ExternalAudioEffectRuntime` and
    /// `hex_devices::external_instrument::ExternalInstrumentRuntime`.
    pub fn exchange_stereo_frames(
        &mut self,
        send_frames: &[[f32; 2]],
        return_out: &mut [[f32; 2]],
    ) -> HardwareBlockOutcome {
        let frames = send_frames
            .len()
            .min(return_out.len())
            .min(self.max_block_frames);

        self.reclaim_recycled_return_blocks();
        let priority_stop_handled = self.sync_control_state();

        let mut sent_to_hardware = false;
        if self.status == HardwareRouteStatus::Active
            && self.mode == HardwareRouteMode::ExternalAudioEffect
            && frames > 0
        {
            if let Ok(mut send_block) = self.free_send.pop() {
                send_block.generation = self.generation;
                send_block.sequence = self.next_sequence;
                self.next_sequence = self.next_sequence.wrapping_add(1);
                send_block.sample_rate = self.sample_rate;
                send_block.frame_count = frames;
                send_block.midi.clear();
                for (i, frame) in send_frames.iter().take(frames).enumerate() {
                    send_block.left[i] = sanitize_finite(frame[0]);
                    send_block.right[i] = sanitize_finite(frame[1]);
                }
                match self.to_hardware.push(send_block) {
                    Ok(()) => {
                        sent_to_hardware = true;
                        self.shared.blocks_sent.fetch_add(1, Ordering::Relaxed);
                    }
                    Err(PushError::Full(block)) => {
                        let _ = self.retire_to_control.push(block);
                        self.shared.send_overruns.fetch_add(1, Ordering::Relaxed);
                    }
                }
            } else {
                self.shared.send_overruns.fetch_add(1, Ordering::Relaxed);
            }
        }

        let (fresh_return, stale_discarded_in_block) = self.pop_fresh_return_block();
        let mut received_from_hardware = false;
        let mut declick_active = false;

        if self.status == HardwareRouteStatus::Active {
            if let Some(return_block) = fresh_return {
                received_from_hardware = true;
                self.shared.blocks_received.fetch_add(1, Ordering::Relaxed);
                if !self.wet_signal_engaged {
                    self.start_fade_in();
                    self.wet_signal_engaged = true;
                }
                let ret_frames = return_block.frame_count.min(frames);
                for (i, out) in return_out.iter_mut().take(frames).enumerate() {
                    let raw = if i < ret_frames {
                        [
                            self.sanitize_return(return_block.left[i]),
                            self.sanitize_return(return_block.right[i]),
                        ]
                    } else {
                        [0.0, 0.0]
                    };
                    if self.fade_in_step < DECLICK_FRAMES {
                        declick_active = true;
                    }
                    *out = self.apply_fade_in(raw);
                }
                if let Err(PushError::Full(block)) = self.free_return.push(return_block) {
                    let _ = self.retire_to_control.push(block);
                }
            } else {
                self.shared.return_underruns.fetch_add(1, Ordering::Relaxed);
                if self.wet_signal_engaged {
                    self.wet_signal_engaged = false;
                    self.start_fade_out();
                }
                for out in return_out.iter_mut().take(frames) {
                    if self.declick_remaining > 0 {
                        declick_active = true;
                    }
                    *out = self.next_fade_out_wet_frame();
                }
            }
        } else {
            if self.wet_signal_engaged {
                self.wet_signal_engaged = false;
                self.start_fade_out();
            }
            for out in return_out.iter_mut().take(frames) {
                if self.declick_remaining > 0 {
                    declick_active = true;
                }
                *out = self.next_fade_out_wet_frame();
            }
        }

        HardwareBlockOutcome {
            generation: self.generation,
            status: self.status,
            frame_count: frames,
            sent_to_hardware,
            received_from_hardware,
            declick_active,
            stale_discarded_in_block,
            priority_stop_handled,
            note_offs_emitted: 0,
            remaining_pending_note_offs: self.pending_note_off_count(),
        }
    }
}

/// Hardware I/O half of the bounded loopback bridge.
///
/// Consumes send blocks from `to_hardware`, returns them to `free_send`, pops free return
/// blocks from `free_return`, and publishes hardware ADC captures into `from_hardware`
/// without allocating or dropping blocks.
pub struct HardwareLoopbackDeviceIo {
    free_send: Producer<Box<HardwareAudioBlock>>,
    to_hardware: Consumer<Box<HardwareAudioBlock>>,
    from_hardware: Producer<Box<HardwareAudioBlock>>,
    free_return: Consumer<Box<HardwareAudioBlock>>,
    shared: Arc<HardwareLoopbackShared>,
}

impl HardwareLoopbackDeviceIo {
    /// Current active callback generation visible to hardware I/O.
    pub fn active_generation(&self) -> u64 {
        self.shared.active_generation.load(Ordering::Acquire)
    }

    /// Pop the next queued send block from `to_hardware`.
    pub fn try_recv_send_block(&mut self) -> Option<Box<HardwareAudioBlock>> {
        self.to_hardware.pop().ok()
    }

    /// Recycle a consumed send block back into `free_send`.
    pub fn recycle_send_block(&mut self, block: Box<HardwareAudioBlock>) {
        let _ = self.free_send.push(block);
    }

    /// Pop a preallocated free return block from `free_return`.
    pub fn try_pop_free_return_block(&mut self) -> Option<Box<HardwareAudioBlock>> {
        self.free_return.pop().ok()
    }

    /// Push a populated return block into `from_hardware`.
    pub fn try_push_return_block(
        &mut self,
        block: Box<HardwareAudioBlock>,
    ) -> Result<(), Box<HardwareAudioBlock>> {
        self.from_hardware
            .push(block)
            .map_err(|PushError::Full(b)| b)
    }

    /// Process one queued send block into one return block via `process` with zero heap
    /// allocations and zero drops. Stamps the return block with the send block's exact
    /// generation and sequence so stale generations are deterministically fenced.
    pub fn process_synthetic_loopback(
        &mut self,
        mut process: impl FnMut(&HardwareAudioBlock, &mut HardwareAudioBlock),
    ) -> bool {
        let Ok(send_block) = self.to_hardware.pop() else {
            return false;
        };
        let Ok(mut return_block) = self.free_return.pop() else {
            let _ = self.free_send.push(send_block);
            return false;
        };
        let frames = send_block
            .frame_count
            .min(HARDWARE_LOOPBACK_MAX_BLOCK_FRAMES);
        return_block.generation = send_block.generation;
        return_block.sequence = send_block.sequence;
        return_block.sample_rate = send_block.sample_rate;
        return_block.frame_count = frames;
        return_block.midi.clear();
        return_block.left[..frames].fill(0.0);
        return_block.right[..frames].fill(0.0);

        process(&send_block, &mut return_block);

        let _ = self.free_send.push(send_block);
        let _ = self.from_hardware.push(return_block);
        true
    }

    /// Push one hardware ADC return block stamped with `generation` (useful for
    /// External Instrument audio-only return or stale-generation fencing tests).
    pub fn push_synthetic_return(
        &mut self,
        generation: u64,
        sequence: u64,
        sample_rate: u32,
        left: &[f32],
        right: &[f32],
    ) -> bool {
        let frames = left
            .len()
            .min(right.len())
            .min(HARDWARE_LOOPBACK_MAX_BLOCK_FRAMES);
        let Ok(mut block) = self.free_return.pop() else {
            return false;
        };
        block.generation = generation;
        block.sequence = sequence;
        block.sample_rate = sample_rate;
        block.frame_count = frames;
        block.midi.clear();
        block.left[..frames].copy_from_slice(&left[..frames]);
        block.right[..frames].copy_from_slice(&right[..frames]);
        self.from_hardware.push(block).is_ok()
    }

    /// Transfer hardware I/O ownership back to control without dropping any blocks.
    pub fn retire_for_control(self) -> RetiredLoopbackDeviceIo {
        RetiredLoopbackDeviceIo { inner: self }
    }
}

/// Configuration for [`HardwareLoopbackCalibrator`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LoopbackCalibrationConfig {
    pub sample_rate: u32,
    pub emit_frame: usize,
    pub max_window_frames: usize,
    pub impulse_amplitude: f32,
    pub detection_threshold: f32,
    pub clip_threshold: f32,
    pub ambiguity_ratio: f32,
    pub dual_polarity: bool,
}

impl LoopbackCalibrationConfig {
    /// Construct a validated default calibration configuration for `sample_rate`.
    pub fn for_sample_rate(
        sample_rate: u32,
        max_window_frames: usize,
    ) -> Result<Self, HardwareRouteError> {
        let cfg = Self {
            sample_rate,
            emit_frame: 0,
            max_window_frames,
            impulse_amplitude: DEFAULT_CALIBRATION_IMPULSE_AMPLITUDE,
            detection_threshold: DEFAULT_CALIBRATION_THRESHOLD,
            clip_threshold: DEFAULT_CALIBRATION_CLIP_THRESHOLD,
            ambiguity_ratio: DEFAULT_CALIBRATION_AMBIGUITY_RATIO,
            dual_polarity: true,
        };
        cfg.validate()?;
        Ok(cfg)
    }

    /// Validate all calibration bounds and numerical invariants.
    pub fn validate(&self) -> Result<(), HardwareRouteError> {
        if !is_supported_device_sample_rate(self.sample_rate) {
            return Err(HardwareRouteError::InvalidSampleRate(self.sample_rate));
        }
        let max_supported = hardware_latency_frames(MAX_HARDWARE_LATENCY_MS, self.sample_rate)
            .map_err(|_| HardwareRouteError::InvalidSampleRate(self.sample_rate))?
            as usize;
        if self.max_window_frames == 0 || self.max_window_frames > max_supported {
            return Err(HardwareRouteError::InvalidCalibrationConfig(
                "max window frames must be within 1..=max hardware latency frames",
            ));
        }
        if self.emit_frame > max_supported {
            return Err(HardwareRouteError::InvalidCalibrationConfig(
                "emit frame exceeds supported latency window",
            ));
        }
        if !self.impulse_amplitude.is_finite()
            || self.impulse_amplitude <= 0.0
            || self.impulse_amplitude >= 1.0
        {
            return Err(HardwareRouteError::InvalidCalibrationConfig(
                "impulse amplitude must be finite and strictly inside (0.0, 1.0)",
            ));
        }
        if !self.detection_threshold.is_finite()
            || self.detection_threshold <= 0.0
            || self.detection_threshold >= self.impulse_amplitude
        {
            return Err(HardwareRouteError::InvalidCalibrationConfig(
                "detection threshold must be positive and below impulse amplitude",
            ));
        }
        if !self.clip_threshold.is_finite()
            || self.clip_threshold <= self.impulse_amplitude
            || self.clip_threshold > 1.0
        {
            return Err(HardwareRouteError::InvalidCalibrationConfig(
                "clip threshold must lie in (impulse_amplitude, 1.0]",
            ));
        }
        if !self.ambiguity_ratio.is_finite()
            || self.ambiguity_ratio <= 0.0
            || self.ambiguity_ratio > 1.0
        {
            return Err(HardwareRouteError::InvalidCalibrationConfig(
                "ambiguity ratio must lie in (0.0, 1.0]",
            ));
        }
        Ok(())
    }

    const fn pulse_len(&self) -> usize {
        if self.dual_polarity { 2 } else { 1 }
    }
}

/// Measured round-trip loopback calibration result.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LoopbackCalibrationResult {
    pub measured_round_trip_frames: u32,
    pub measured_round_trip_ms: f32,
    pub peak_amplitude: f32,
    pub residual_frames: i32,
}

impl LoopbackCalibrationResult {
    /// Compute signed residual timing error (`measured - compensation`) after applying
    /// `compensation_frames`.
    pub fn residual_with_compensation(&self, compensation_frames: u32) -> i32 {
        (i64::from(self.measured_round_trip_frames) - i64::from(compensation_frames))
            .clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32
    }

    /// Build a [`HardwareLatencyAccounting`] record applying this measured round-trip.
    pub fn to_latency_accounting(
        &self,
        sample_rate: u32,
        algorithmic_pdc_frames: u32,
        live_monitoring_latency_frames: u32,
        compensation_enabled: bool,
    ) -> Result<HardwareLatencyAccounting, HardwareRouteError> {
        HardwareLatencyAccounting::new(
            sample_rate,
            algorithmic_pdc_frames,
            self.measured_round_trip_frames,
            live_monitoring_latency_frames,
            compensation_enabled,
            false,
        )
    }
}

/// Deterministic zero-allocation-on-callback round-trip impulse loopback calibrator.
///
/// Preallocates its fixed capture buffers strictly on construction (control thread).
/// Emits a bounded single-sample or signed dual-polarity `[+A, -A]` pulse at exact
/// `emit_frame`, records incoming stereo return frames without allocating, and analyzes
/// correlation peaks while rejecting absent/silent, clipped, ambiguous, or out-of-window
/// returns.
pub struct HardwareLoopbackCalibrator {
    config: LoopbackCalibrationConfig,
    capture_left: Vec<f32>,
    capture_right: Vec<f32>,
    emitted_frames: usize,
    captured_frames: usize,
    max_return_abs: f32,
    overshoot_frames: usize,
}

impl HardwareLoopbackCalibrator {
    /// Prepare a calibrator after verifying route admission, feedback-guard safety, and
    /// active endpoint sample rate.
    pub fn new_for_route(
        config: LoopbackCalibrationConfig,
        send: &HardwareAudioPortRef,
        return_port: &HardwareAudioPortRef,
        feedback_guard_enabled: bool,
        discovered: &[HardwareEndpointDescriptor],
    ) -> Result<Self, HardwareRouteError> {
        config.validate()?;
        let _admission = HardwareRouteAdmission::admit_effect(
            send,
            return_port,
            config.sample_rate,
            feedback_guard_enabled,
            discovered,
        )?;
        Ok(Self::allocate_unchecked(config))
    }

    /// Prepare a calibrator gated on an active [`HardwareLoopbackControl`] route.
    ///
    /// Refuses calibration whenever the route is not `Active`, sample rate mismatches, or
    /// feedback guard blocks aliased ports.
    pub fn from_control(
        config: LoopbackCalibrationConfig,
        control: &HardwareLoopbackControl,
    ) -> Result<Self, HardwareRouteError> {
        config.validate()?;
        let id = control.identity();
        if id.mode == HardwareRouteMode::ExternalAudioEffect
            && id.feedback_guard_enabled
            && hardware_ports_alias(&id.send, &id.return_port)
        {
            return Err(HardwareRouteError::FeedbackGuardBlocked {
                port_id: id.send.port_id.clone(),
                channel_pair: id.send.channel_pair,
            });
        }
        let status = control.desired_status();
        if status != HardwareRouteStatus::Active {
            return Err(HardwareRouteError::CalibrationRouteUnavailable(status));
        }
        if control.expected_sample_rate() != config.sample_rate {
            return Err(HardwareRouteError::SampleRateMismatch {
                role: "calibration",
                expected_hz: config.sample_rate,
                actual_hz: control.expected_sample_rate(),
            });
        }
        Ok(Self::allocate_unchecked(config))
    }

    fn allocate_unchecked(config: LoopbackCalibrationConfig) -> Self {
        let overshoot_frames = config.max_window_frames.min(1_024);
        let total_capacity = config
            .emit_frame
            .saturating_add(config.max_window_frames)
            .saturating_add(overshoot_frames)
            .saturating_add(config.pulse_len());
        Self {
            config,
            capture_left: vec![0.0; total_capacity],
            capture_right: vec![0.0; total_capacity],
            emitted_frames: 0,
            captured_frames: 0,
            max_return_abs: 0.0,
            overshoot_frames,
        }
    }

    /// Minimum return frames required to cover `emit_frame + max_window_frames + pulse_len`.
    pub const fn required_capture_frames(&self) -> usize {
        self.config.emit_frame + self.config.max_window_frames + self.config.pulse_len()
    }

    /// Total preallocated capture buffer capacity (including out-of-window overshoot margin).
    pub fn total_capture_capacity(&self) -> usize {
        self.capture_left.len()
    }

    /// True once at least [`Self::required_capture_frames`] have been recorded.
    pub const fn is_capture_complete(&self) -> bool {
        self.captured_frames >= self.required_capture_frames()
    }

    /// Reset emission and capture cursors in-place with zero heap allocations.
    pub fn reset(&mut self) {
        self.capture_left.fill(0.0);
        self.capture_right.fill(0.0);
        self.emitted_frames = 0;
        self.captured_frames = 0;
        self.max_return_abs = 0.0;
    }

    /// Render the next send block on callback (zero heap allocations).
    ///
    /// Emits `[+A, -A]` at `emit_frame..=emit_frame + 1` when `dual_polarity` is enabled,
    /// or `[+A]` at `emit_frame` otherwise.
    pub fn render_send_block(&mut self, out_left: &mut [f32], out_right: &mut [f32]) {
        let frames = out_left.len().min(out_right.len());
        out_left[..frames].fill(0.0);
        out_right[..frames].fill(0.0);

        let block_start = self.emitted_frames;
        let emit_pos = self.config.emit_frame;
        let amp = self.config.impulse_amplitude;

        if emit_pos >= block_start && emit_pos < block_start + frames {
            let local = emit_pos - block_start;
            out_left[local] = amp;
            out_right[local] = amp;
        }
        if self.config.dual_polarity {
            let neg_pos = emit_pos + 1;
            if neg_pos >= block_start && neg_pos < block_start + frames {
                let local = neg_pos - block_start;
                out_left[local] = -amp;
                out_right[local] = -amp;
            }
        }
        self.emitted_frames = self.emitted_frames.saturating_add(frames);
    }

    /// Record the next hardware return block on callback into preallocated storage
    /// (zero heap allocations).
    pub fn record_return_block(&mut self, in_left: &[f32], in_right: &[f32]) {
        let frames = in_left.len().min(in_right.len());
        let capacity = self.capture_left.len();
        for i in 0..frames {
            if self.captured_frames >= capacity {
                break;
            }
            let l = sanitize_finite(in_left[i]);
            let r = sanitize_finite(in_right[i]);
            let peak = l.abs().max(r.abs());
            if peak > self.max_return_abs {
                self.max_return_abs = peak;
            }
            self.capture_left[self.captured_frames] = l;
            self.capture_right[self.captured_frames] = r;
            self.captured_frames += 1;
        }
    }

    /// Analyze captured return samples and report exact round-trip frames, milliseconds,
    /// peak correlation amplitude, and residual relative to `applied_compensation_frames`.
    pub fn analyze(
        &self,
        applied_compensation_frames: u32,
    ) -> Result<LoopbackCalibrationResult, HardwareRouteError> {
        let required = self.required_capture_frames();
        if self.captured_frames < required {
            return Err(HardwareRouteError::CalibrationIncomplete {
                captured_frames: self.captured_frames,
                required_frames: required,
            });
        }
        if self.max_return_abs >= self.config.clip_threshold {
            return Err(HardwareRouteError::CalibrationClippedReturn {
                peak: self.max_return_abs,
            });
        }

        let pulse_len = self.config.pulse_len();
        let search_start = self.config.emit_frame;
        let max_searchable = self
            .captured_frames
            .saturating_sub(pulse_len)
            .min(search_start + self.config.max_window_frames + self.overshoot_frames);

        if max_searchable < search_start {
            return Err(HardwareRouteError::CalibrationIncomplete {
                captured_frames: self.captured_frames,
                required_frames: required,
            });
        }

        let mut primary_idx = search_start;
        let mut primary_val = 0.0f32;
        for idx in search_start..=max_searchable {
            let score = self.correlation_score(idx);
            if score > primary_val {
                primary_val = score;
                primary_idx = idx;
            }
        }

        if primary_val < self.config.detection_threshold {
            return Err(HardwareRouteError::CalibrationNoReturnSignal {
                peak: primary_val,
                threshold: self.config.detection_threshold,
            });
        }

        // Reject ambiguous secondary peaks outside the immediate pulse correlation lobe.
        let exclusion_radius = if self.config.dual_polarity {
            2usize
        } else {
            1usize
        };
        let ambiguity_floor =
            (primary_val * self.config.ambiguity_ratio).max(self.config.detection_threshold);
        let mut secondary_idx: Option<usize> = None;
        let mut secondary_val = 0.0f32;
        for idx in search_start..=max_searchable {
            if idx.abs_diff(primary_idx) < exclusion_radius {
                continue;
            }
            let score = self.correlation_score(idx);
            if score >= ambiguity_floor && score > secondary_val {
                secondary_val = score;
                secondary_idx = Some(idx);
            }
        }
        if let Some(sec_idx) = secondary_idx {
            return Err(HardwareRouteError::CalibrationAmbiguousPeak {
                primary_frame: (primary_idx - search_start) as u32,
                secondary_frame: (sec_idx - search_start) as u32,
            });
        }

        let measured_round_trip_frames = (primary_idx - search_start) as u32;
        if measured_round_trip_frames > self.config.max_window_frames as u32 {
            return Err(HardwareRouteError::CalibrationOutOfRange {
                measured_frames: measured_round_trip_frames,
                max_frames: self.config.max_window_frames as u32,
            });
        }

        let measured_round_trip_ms = (f64::from(measured_round_trip_frames) * 1_000.0
            / f64::from(self.config.sample_rate)) as f32;
        let residual_frames = (i64::from(measured_round_trip_frames)
            - i64::from(applied_compensation_frames))
        .clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32;

        Ok(LoopbackCalibrationResult {
            measured_round_trip_frames,
            measured_round_trip_ms,
            peak_amplitude: primary_val,
            residual_frames,
        })
    }

    #[inline]
    fn correlation_score(&self, idx: usize) -> f32 {
        if self.config.dual_polarity {
            let l = 0.5 * (self.capture_left[idx] - self.capture_left[idx + 1]);
            let r = 0.5 * (self.capture_right[idx] - self.capture_right[idx + 1]);
            l.abs().max(r.abs())
        } else {
            self.capture_left[idx]
                .abs()
                .max(self.capture_right[idx].abs())
        }
    }
}

#[inline]
fn sanitize_finite(sample: f32) -> f32 {
    if sample.is_finite() { sample } else { 0.0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_endpoints_48k() -> Vec<HardwareEndpointDescriptor> {
        vec![
            HardwareEndpointDescriptor::new("coreaudio:interface-a", 4, 48_000).unwrap(),
            HardwareEndpointDescriptor::new("coreaudio:interface-b", 2, 48_000).unwrap(),
        ]
    }

    fn effect_config(
        send: HardwareAudioPortRef,
        ret: HardwareAudioPortRef,
        feedback_guard_enabled: bool,
    ) -> HardwareLoopbackConfig {
        HardwareLoopbackConfig {
            identity: HardwareRouteIdentity::external_audio_effect(
                send,
                ret,
                feedback_guard_enabled,
            ),
            sample_rate: 48_000,
            max_block_frames: 64,
            slot_capacity: 4,
            send_gain: 1.0,
            return_gain: 1.0,
            dry_wet: 1.0,
            initial_status: HardwareRouteStatus::Active,
        }
    }

    fn instrument_config(
        midi_out: HardwareMidiPortRef,
        audio_return: HardwareAudioPortRef,
    ) -> HardwareLoopbackConfig {
        HardwareLoopbackConfig {
            identity: HardwareRouteIdentity::external_instrument(midi_out, audio_return),
            sample_rate: 48_000,
            max_block_frames: 64,
            slot_capacity: 4,
            send_gain: 1.0,
            return_gain: 1.0,
            dry_wet: 1.0,
            initial_status: HardwareRouteStatus::Active,
        }
    }

    fn assert_lowercase(text: &str) {
        assert!(
            !text.chars().any(char::is_uppercase),
            "user-facing hardware routing message must be lowercase: {text:?}"
        );
    }

    #[test]
    fn port_admission_matches_exact_port_id_and_refuses_invalid_or_rebound_routes() {
        let send = HardwareAudioPortRef::new("coreaudio:interface-a", 2).unwrap();
        let ret = HardwareAudioPortRef::new("coreaudio:interface-b", 1).unwrap();
        let endpoints = sample_endpoints_48k();

        let admitted = HardwareRouteAdmission::admit_effect(&send, &ret, 48_000, true, &endpoints)
            .expect("exact port_id match must succeed");
        assert_eq!(admitted.send.as_ref(), Some(&send));
        assert_eq!(admitted.return_port, ret);
        assert_eq!(admitted.sample_rate, 48_000);

        // Reordering discovered endpoints must NOT shift binding by array index.
        let mut reordered = endpoints.clone();
        reordered.reverse();
        let admitted_reordered =
            HardwareRouteAdmission::admit_effect(&send, &ret, 48_000, true, &reordered)
                .expect("reordered endpoints must still match exact port_id");
        assert_eq!(admitted_reordered, admitted);

        // Empty / unassigned ports are refused explicitly.
        let unassigned = HardwareAudioPortRef::unassigned();
        let err_send =
            HardwareRouteAdmission::admit_effect(&unassigned, &ret, 48_000, true, &endpoints)
                .unwrap_err();
        assert_eq!(err_send, HardwareRouteError::UnassignedSendPort);
        assert_lowercase(&err_send.to_string());

        let err_ret =
            HardwareRouteAdmission::admit_effect(&send, &unassigned, 48_000, true, &endpoints)
                .unwrap_err();
        assert_eq!(err_ret, HardwareRouteError::UnassignedReturnPort);
        assert_lowercase(&err_ret.to_string());

        // Missing / disconnected endpoint never falls back to index 0.
        let missing = HardwareAudioPortRef::new("coreaudio:missing-box", 0).unwrap();
        let err_missing =
            HardwareRouteAdmission::admit_effect(&missing, &ret, 48_000, true, &endpoints)
                .unwrap_err();
        assert_eq!(
            err_missing,
            HardwareRouteError::EndpointMissing {
                role: "send",
                port_id: "coreaudio:missing-box".into(),
            }
        );
        assert_lowercase(&err_missing.to_string());

        // Out-of-range stereo channel pair is refused.
        let oob_pair = HardwareAudioPortRef::new("coreaudio:interface-b", 2).unwrap();
        let err_oob =
            HardwareRouteAdmission::admit_effect(&send, &oob_pair, 48_000, true, &endpoints)
                .unwrap_err();
        assert_eq!(
            err_oob,
            HardwareRouteError::ChannelPairOutOfRange {
                role: "return",
                requested: 2,
                available_pairs: 2,
            }
        );
        assert_lowercase(&err_oob.to_string());

        // Sample-rate mismatch is refused.
        let err_rate = HardwareRouteAdmission::admit_effect(&send, &ret, 96_000, true, &endpoints)
            .unwrap_err();
        assert_eq!(
            err_rate,
            HardwareRouteError::SampleRateMismatch {
                role: "send",
                expected_hz: 96_000,
                actual_hz: 48_000,
            }
        );
        assert_lowercase(&err_rate.to_string());

        // Aliased send/return pair is refused when feedback_guard_enabled == true,
        // and admitted only when feedback_guard_enabled == false.
        let aliased = HardwareAudioPortRef::new("coreaudio:interface-a", 0).unwrap();
        let err_fb =
            HardwareRouteAdmission::admit_effect(&aliased, &aliased, 48_000, true, &endpoints)
                .unwrap_err();
        assert_eq!(
            err_fb,
            HardwareRouteError::FeedbackGuardBlocked {
                port_id: "coreaudio:interface-a".into(),
                channel_pair: 0,
            }
        );
        assert_lowercase(&err_fb.to_string());
        assert!(
            HardwareRouteAdmission::admit_effect(&aliased, &aliased, 48_000, false, &endpoints)
                .is_ok()
        );
    }

    #[test]
    fn latency_accounting_distinguishes_pdc_round_trip_monitoring_and_residual() {
        let compensated = HardwareLatencyAccounting::new(48_000, 128, 480, 96, true, false)
            .expect("valid compensated accounting");
        assert_eq!(compensated.algorithmic_pdc_frames, 128);
        assert_eq!(compensated.measured_round_trip_frames, 480);
        assert_eq!(compensated.live_monitoring_latency_frames, 96);
        assert_eq!(compensated.applied_compensation_frames, 480);
        assert_eq!(compensated.residual_timing_frames, 0);
        assert_eq!(compensated.total_graph_pdc_frames(), 608);

        let uncompensated = HardwareLatencyAccounting::new(48_000, 128, 480, 96, false, false)
            .expect("valid uncompensated accounting");
        assert_eq!(uncompensated.applied_compensation_frames, 0);
        assert_eq!(uncompensated.residual_timing_frames, 480);
        assert_eq!(uncompensated.total_graph_pdc_frames(), 128);

        let overcompensated =
            HardwareLatencyAccounting::with_explicit_compensation(48_000, 64, 480, 96, 512)
                .expect("explicit overcompensation");
        assert_eq!(overcompensated.residual_timing_frames, -32);
    }

    #[test]
    fn synthetic_loopback_calibrator_detects_exact_delays_and_rejects_failures() {
        let send = HardwareAudioPortRef::new("coreaudio:interface-a", 0).unwrap();
        let ret = HardwareAudioPortRef::new("coreaudio:interface-a", 1).unwrap();
        let endpoints = sample_endpoints_48k();

        for delay_frames in [0usize, 64, 256, 480] {
            let mut cfg = LoopbackCalibrationConfig::for_sample_rate(48_000, 1_024).unwrap();
            cfg.emit_frame = 16;
            let mut calibrator =
                HardwareLoopbackCalibrator::new_for_route(cfg, &send, &ret, true, &endpoints)
                    .expect("prepare calibrator");

            // Synthetic delay line simulating hardware round-trip loopback.
            let mut delay_l = vec![0.0f32; delay_frames];
            let mut delay_r = vec![0.0f32; delay_frames];
            let mut delay_cursor = 0usize;
            let mut send_l = [0.0f32; 64];
            let mut send_r = [0.0f32; 64];
            let mut ret_l = [0.0f32; 64];
            let mut ret_r = [0.0f32; 64];

            while !calibrator.is_capture_complete() {
                calibrator.render_send_block(&mut send_l, &mut send_r);
                for i in 0..64 {
                    if delay_frames == 0 {
                        ret_l[i] = send_l[i];
                        ret_r[i] = send_r[i];
                    } else {
                        ret_l[i] = delay_l[delay_cursor];
                        ret_r[i] = delay_r[delay_cursor];
                        delay_l[delay_cursor] = send_l[i];
                        delay_r[delay_cursor] = send_r[i];
                        delay_cursor = (delay_cursor + 1) % delay_frames;
                    }
                }
                calibrator.record_return_block(&ret_l, &ret_r);
            }

            let initial = calibrator.analyze(0).expect("detect exact impulse");
            assert_eq!(initial.measured_round_trip_frames, delay_frames as u32);
            assert!(
                (initial.peak_amplitude - DEFAULT_CALIBRATION_IMPULSE_AMPLITUDE).abs() < 1.0e-5
            );
            assert_eq!(initial.residual_frames, delay_frames as i32);

            if delay_frames == 480 {
                assert!((initial.measured_round_trip_ms - 10.0).abs() < 1.0e-4);
            }

            let compensated = calibrator
                .analyze(initial.measured_round_trip_frames)
                .expect("re-analyze with applied compensation");
            assert_eq!(compensated.residual_frames, 0);
            assert_eq!(
                initial.residual_with_compensation(initial.measured_round_trip_frames),
                0
            );
        }

        // Negative control 1: silent return -> CalibrationNoReturnSignal.
        let cfg = LoopbackCalibrationConfig::for_sample_rate(48_000, 512).unwrap();
        let mut silent_cal =
            HardwareLoopbackCalibrator::new_for_route(cfg, &send, &ret, true, &endpoints).unwrap();
        let zeros = [0.0f32; 64];
        while !silent_cal.is_capture_complete() {
            silent_cal.record_return_block(&zeros, &zeros);
        }
        let err_silent = silent_cal.analyze(0).unwrap_err();
        assert!(matches!(
            err_silent,
            HardwareRouteError::CalibrationNoReturnSignal { .. }
        ));
        assert_lowercase(&err_silent.to_string());

        // Negative control 2: sub-threshold noise -> CalibrationNoReturnSignal.
        silent_cal.reset();
        let noise = [0.05f32; 64];
        while !silent_cal.is_capture_complete() {
            silent_cal.record_return_block(&noise, &noise);
        }
        assert!(matches!(
            silent_cal.analyze(0),
            Err(HardwareRouteError::CalibrationNoReturnSignal { .. })
        ));

        // Negative control 3: clipped return -> CalibrationClippedReturn.
        silent_cal.reset();
        let mut clipped = [0.0f32; 64];
        clipped[10] = 1.0;
        clipped[11] = -1.0;
        silent_cal.record_return_block(&clipped, &clipped);
        while !silent_cal.is_capture_complete() {
            silent_cal.record_return_block(&zeros, &zeros);
        }
        let err_clip = silent_cal.analyze(0).unwrap_err();
        assert!(matches!(
            err_clip,
            HardwareRouteError::CalibrationClippedReturn { .. }
        ));
        assert_lowercase(&err_clip.to_string());

        // Negative control 4: ambiguous double peak -> CalibrationAmbiguousPeak.
        silent_cal.reset();
        let mut double_peak = [0.0f32; 64];
        double_peak[8] = 0.5;
        double_peak[9] = -0.5;
        double_peak[32] = 0.5;
        double_peak[33] = -0.5;
        silent_cal.record_return_block(&double_peak, &double_peak);
        while !silent_cal.is_capture_complete() {
            silent_cal.record_return_block(&zeros, &zeros);
        }
        let err_ambig = silent_cal.analyze(0).unwrap_err();
        assert!(matches!(
            err_ambig,
            HardwareRouteError::CalibrationAmbiguousPeak { .. }
        ));
        assert_lowercase(&err_ambig.to_string());

        // Negative control 5: out-of-window delay -> CalibrationOutOfRange.
        let tight_cfg = LoopbackCalibrationConfig::for_sample_rate(48_000, 128).unwrap();
        let mut oow_cal =
            HardwareLoopbackCalibrator::new_for_route(tight_cfg, &send, &ret, true, &endpoints)
                .unwrap();
        // Place valid impulse at frame 200 (past 128 window, within overshoot capture).
        let mut block = [0.0f32; 64];
        for blk_idx in 0..5 {
            block.fill(0.0);
            if blk_idx == 3 {
                // frame 192 + 8 = 200
                block[8] = 0.5;
                block[9] = -0.5;
            }
            oow_cal.record_return_block(&block, &block);
        }
        let err_oow = oow_cal.analyze(0).unwrap_err();
        assert_eq!(
            err_oow,
            HardwareRouteError::CalibrationOutOfRange {
                measured_frames: 200,
                max_frames: 128,
            }
        );
        assert_lowercase(&err_oow.to_string());

        // Negative control 6: feedback guard refuses calibration on aliased ports.
        let err_fb = HardwareLoopbackCalibrator::new_for_route(cfg, &send, &send, true, &endpoints)
            .err()
            .expect("aliased feedback guard must refuse calibration");
        assert!(matches!(
            err_fb,
            HardwareRouteError::FeedbackGuardBlocked { .. }
        ));
        assert_lowercase(&err_fb.to_string());

        // Negative control 7: disconnected or rate-mismatched route refuses calibration.
        let wrong_rate_endpoints =
            vec![HardwareEndpointDescriptor::new("coreaudio:interface-a", 4, 96_000).unwrap()];
        let err_rate = HardwareLoopbackCalibrator::new_for_route(
            cfg,
            &send,
            &ret,
            true,
            &wrong_rate_endpoints,
        )
        .err()
        .expect("rate mismatch must refuse calibration");
        assert!(matches!(
            err_rate,
            HardwareRouteError::SampleRateMismatch { .. }
        ));
    }

    #[test]
    fn external_audio_effect_mix_sanitization_declick_disconnect_rate_change_and_reclaim() {
        let send = HardwareAudioPortRef::new("coreaudio:interface-a", 0).unwrap();
        let ret = HardwareAudioPortRef::new("coreaudio:interface-a", 1).unwrap();
        let drops = Arc::new(AtomicUsize::new(0));
        let mut cfg = effect_config(send.clone(), ret.clone(), true);
        cfg.send_gain = 0.5;
        cfg.return_gain = 2.0;
        cfg.dry_wet = 0.5;

        let (mut control, mut callback, mut device_io) =
            HardwareLoopbackPair::new_with_drop_counter(cfg, Some(Arc::clone(&drops)))
                .unwrap()
                .split();

        let in_l = [0.4f32; 64];
        let in_r = [-0.4f32; 64];
        let mut out_l = [0.0f32; 64];
        let mut out_r = [0.0f32; 64];

        // Prime first send block; loopback echoes send scaled by 1.0 (send_gain=0.5 -> 0.2,
        // return_gain=2.0 -> wet=0.4, dry=0.4, dry_wet=0.5 -> out=0.4).
        let first = callback.process_effect_block(&in_l, &in_r, &mut out_l, &mut out_r);
        assert!(first.sent_to_hardware);
        assert!(!first.received_from_hardware);
        assert!(device_io.process_synthetic_loopback(|s, r| {
            let n = s.frame_count;
            r.left[..n].copy_from_slice(&s.left[..n]);
            r.right[..n].copy_from_slice(&s.right[..n]);
        }));

        let second = callback.process_effect_block(&in_l, &in_r, &mut out_l, &mut out_r);
        assert!(second.received_from_hardware);
        assert!(second.declick_active, "initial engagement must fade in");
        // Verify smooth fade-in over first 32 frames and exact mix after settling.
        assert!((out_l[0] - (0.4 * 0.5 + (0.4 / 32.0) * 0.5)).abs() < 1.0e-5);
        assert!((out_l[31] - 0.4).abs() < 1.0e-5);
        assert!((out_l[63] - 0.4).abs() < 1.0e-5);
        assert!((out_r[63] - (-0.4)).abs() < 1.0e-5);

        // Non-finite hardware return samples are sanitized cleanly to 0.0.
        assert!(device_io.process_synthetic_loopback(|s, r| {
            r.left[..s.frame_count].fill(f32::NAN);
            r.right[..s.frame_count].fill(f32::INFINITY);
        }));
        let non_finite = callback.process_effect_block(&in_l, &in_r, &mut out_l, &mut out_r);
        assert!(non_finite.received_from_hardware);
        assert!(out_l.iter().all(|s| s.is_finite()));
        assert!(out_r.iter().all(|s| s.is_finite()));
        assert!((out_l[0] - 0.2).abs() < 1.0e-5);
        assert_eq!(control.diagnostics().non_finite_return_samples, 128);

        // Re-establish steady wet signal (0.8 wet, dry_wet = 1.0) to measure disconnect de-click.
        callback.set_gains(1.0, 1.0, 1.0).unwrap();
        assert!(device_io.process_synthetic_loopback(|s, r| {
            r.left[..s.frame_count].fill(0.8);
            r.right[..s.frame_count].fill(-0.8);
        }));
        let steady = callback.process_effect_block(&in_l, &in_r, &mut out_l, &mut out_r);
        assert!(steady.received_from_hardware);
        assert!((out_l[63] - 0.8).abs() < 1.0e-5);

        // Disconnect preserves saved identity and linearly de-clicks wet output to 0.0 over 32 frames.
        control.notify_disconnected();
        assert_eq!(control.identity().send, send);
        assert_eq!(control.identity().return_port, ret);
        assert_eq!(control.desired_status(), HardwareRouteStatus::Disconnected);

        let disconnected = callback.process_effect_block(&in_l, &in_r, &mut out_l, &mut out_r);
        assert_eq!(disconnected.status, HardwareRouteStatus::Disconnected);
        assert!(disconnected.declick_active);
        assert!(!disconnected.sent_to_hardware);
        let mut prev = 0.8f32;
        for &sample in &out_l[..DECLICK_FRAMES] {
            assert!(
                (prev - sample).abs() <= (0.8 / DECLICK_FRAMES as f32) + 1.0e-5,
                "de-click step must stay bounded: prev={prev} next={sample}"
            );
            prev = sample;
        }
        assert_eq!(out_l[DECLICK_FRAMES - 1], 0.0);
        assert_eq!(out_l[63], 0.0);

        // Rate mismatch transitions to RateMismatch while keeping saved identity intact.
        let endpoints_48k = sample_endpoints_48k();
        let err_rate = control
            .notify_rate_changed(96_000, &endpoints_48k, None)
            .unwrap_err();
        assert!(matches!(
            err_rate,
            HardwareRouteError::SampleRateMismatch { .. }
        ));
        assert_eq!(control.desired_status(), HardwareRouteStatus::RateMismatch);
        assert_eq!(control.identity().send, send);
        assert_eq!(control.identity().return_port, ret);
        let rate_blk = callback.process_effect_block(&in_l, &in_r, &mut out_l, &mut out_r);
        assert_eq!(rate_blk.status, HardwareRouteStatus::RateMismatch);

        // Reconnect at matching 96 kHz restores Active atomically.
        let endpoints_96k =
            vec![HardwareEndpointDescriptor::new("coreaudio:interface-a", 4, 96_000).unwrap()];
        let re_admitted = control
            .reconnect(96_000, &endpoints_96k, None)
            .expect("reconnect at matching rate");
        assert_eq!(re_admitted.sample_rate, 96_000);
        assert_eq!(control.desired_status(), HardwareRouteStatus::Active);

        let recovered = callback.process_effect_block(&in_l, &in_r, &mut out_l, &mut out_r);
        assert_eq!(recovered.status, HardwareRouteStatus::Active);
        assert!(recovered.sent_to_hardware);

        // Zero drops occurred during callback processing; 100% reclaim strictly on control.
        assert_eq!(drops.load(Ordering::Acquire), 0);
        let retired_cb = callback.retire_for_control();
        let retired_io = device_io.retire_for_control();
        assert_eq!(drops.load(Ordering::Acquire), 0);
        let report = control.reclaim(retired_cb, retired_io);
        assert_eq!(report.reclaimed_send_blocks, 4);
        assert_eq!(report.reclaimed_return_blocks, 4);
        assert_eq!(report.total_reclaimed_blocks, 8);
        assert_eq!(drops.load(Ordering::Acquire), 8);
    }

    #[test]
    fn external_instrument_full_queue_stop_emits_all_note_offs_and_fences_stale_return() {
        let midi_out = HardwareMidiPortRef::new("coremidi:prophet-6", 3).unwrap();
        let audio_ret = HardwareAudioPortRef::new("coreaudio:interface-a", 1).unwrap();
        let drops = Arc::new(AtomicUsize::new(0));
        let (mut control, mut callback, mut device_io) =
            HardwareLoopbackPair::new_with_drop_counter(
                instrument_config(midi_out, audio_ret),
                Some(Arc::clone(&drops)),
            )
            .unwrap()
            .split();

        let mut out_l = [0.0f32; 64];
        let mut out_r = [0.0f32; 64];
        let mut cleanup = [SENTINEL_MIDI_MESSAGE; 16];

        // Queue notes across multiple channels while NOT draining `to_hardware` so the
        // send ring saturates completely (`slot_capacity == 4`).
        let held_notes = [(1u8, 60u8), (1, 64), (3, 48), (10, 36), (16, 127)];
        let mut note_on_batch = Vec::new();
        for &(channel, pitch) in &held_notes {
            note_on_batch.push(HardwareMidiMessage::NoteOn {
                channel,
                pitch,
                velocity: 100,
                sample_offset: 0,
            });
        }

        // First block sends notes and fills slot 1; next 3 blocks fill slots 2..=4.
        let gen_before_stop = callback.active_generation();
        let first =
            callback.process_instrument_block(&note_on_batch, &mut out_l, &mut out_r, &mut cleanup);
        assert!(first.sent_to_hardware);
        assert_eq!(callback.active_note_count(), held_notes.len());
        for &(ch, pitch) in &held_notes {
            assert!(callback.has_active_note(ch, pitch));
        }
        for _ in 0..3 {
            let blk = callback.process_instrument_block(&[], &mut out_l, &mut out_r, &mut cleanup);
            assert!(blk.sent_to_hardware);
        }
        // Fifth block proves `to_hardware` is completely full (send overrun).
        let saturated =
            callback.process_instrument_block(&[], &mut out_l, &mut out_r, &mut cleanup);
        assert!(!saturated.sent_to_hardware);
        assert_eq!(control.diagnostics().send_overruns, 1);

        // Push a return block stamped with the pre-stop generation to simulate in-flight audio.
        assert!(device_io.push_synthetic_return(
            gen_before_stop,
            1,
            48_000,
            &[0.9f32; 64],
            &[-0.9f32; 64],
        ));

        // Now trigger priority Stop while `to_hardware` is completely full!
        control.request_stop();
        let stopped = callback.process_instrument_block(&[], &mut out_l, &mut out_r, &mut cleanup);
        assert!(stopped.priority_stop_handled);
        assert_eq!(stopped.status, HardwareRouteStatus::Stopped);
        assert!(callback.active_generation() > gen_before_stop);
        assert_eq!(callback.active_note_count(), 0);
        assert_eq!(stopped.note_offs_emitted, held_notes.len());
        assert_eq!(stopped.remaining_pending_note_offs, 0);
        // Stale pre-stop return block must be fenced into `retire_to_control`, never mixed!
        assert_eq!(stopped.stale_discarded_in_block, 1);
        assert_eq!(out_l, [0.0f32; 64]);
        assert_eq!(out_r, [0.0f32; 64]);

        // Verify every single held note received a deterministic Note-Off in ascending order.
        let emitted: Vec<(u8, u8)> = cleanup[..stopped.note_offs_emitted]
            .iter()
            .map(|msg| match *msg {
                HardwareMidiMessage::NoteOff {
                    channel,
                    pitch,
                    velocity,
                    ..
                } => {
                    assert_eq!(velocity, 0);
                    (channel, pitch)
                }
                other => panic!("expected NoteOff cleanup message, got {other:?}"),
            })
            .collect();
        assert_eq!(emitted, held_notes);

        // Pumping retired blocks recycles the fenced stale block back to callback.
        assert_eq!(control.pump_retired_to_callback(), 1);

        // Reconnect and verify Disconnect also deterministically latches note-offs.
        let endpoints = sample_endpoints_48k();
        let midi_ports = ["coremidi:prophet-6"];
        control
            .reconnect(48_000, &endpoints, Some(&midi_ports))
            .expect("reconnect external instrument");
        let re_note = [HardwareMidiMessage::NoteOn {
            channel: 7,
            pitch: 55,
            velocity: 90,
            sample_offset: 0,
        }];
        let active_blk =
            callback.process_instrument_block(&re_note, &mut out_l, &mut out_r, &mut cleanup);
        assert_eq!(active_blk.status, HardwareRouteStatus::Active);
        assert!(callback.has_active_note(7, 55));

        control.notify_disconnected();
        let disc_blk = callback.process_instrument_block(&[], &mut out_l, &mut out_r, &mut cleanup);
        assert_eq!(disc_blk.status, HardwareRouteStatus::Disconnected);
        assert_eq!(disc_blk.note_offs_emitted, 1);
        assert_eq!(callback.active_note_count(), 0);
        assert_eq!(
            cleanup[0],
            HardwareMidiMessage::NoteOff {
                channel: 7,
                pitch: 55,
                velocity: 0,
                sample_offset: 0,
            }
        );

        // Reclaim 100% strictly on control.
        assert_eq!(drops.load(Ordering::Acquire), 0);
        let report = control.reclaim(
            callback.retire_for_control(),
            device_io.retire_for_control(),
        );
        assert_eq!(report.total_reclaimed_blocks, 8);
        assert_eq!(drops.load(Ordering::Acquire), 8);
    }

    #[test]
    fn partial_note_off_drain_never_drops_remaining_notes() {
        let midi_out = HardwareMidiPortRef::new("coremidi:synth", 1).unwrap();
        let audio_ret = HardwareAudioPortRef::new("coreaudio:interface-a", 0).unwrap();
        let (control, mut callback, device_io) =
            HardwareLoopbackPair::new(instrument_config(midi_out, audio_ret))
                .unwrap()
                .split();

        let notes = [
            HardwareMidiMessage::NoteOn {
                channel: 1,
                pitch: 60,
                velocity: 100,
                sample_offset: 0,
            },
            HardwareMidiMessage::NoteOn {
                channel: 2,
                pitch: 64,
                velocity: 100,
                sample_offset: 0,
            },
            HardwareMidiMessage::NoteOn {
                channel: 3,
                pitch: 67,
                velocity: 100,
                sample_offset: 0,
            },
        ];
        let mut out_l = [0.0f32; 64];
        let mut out_r = [0.0f32; 64];
        let mut tiny_cleanup = [SENTINEL_MIDI_MESSAGE; 2];

        let _ = callback.process_instrument_block(&notes, &mut out_l, &mut out_r, &mut []);
        assert_eq!(callback.active_note_count(), 3);

        // Drain into a 2-slot buffer -> emits first 2, preserves 3rd for next drain!
        let first_emitted = callback.trigger_stop(&mut tiny_cleanup);
        assert_eq!(first_emitted, 2);
        assert_eq!(callback.pending_note_off_count(), 1);

        let second_emitted = callback.drain_pending_note_offs(&mut tiny_cleanup);
        assert_eq!(second_emitted, 1);
        assert_eq!(callback.pending_note_off_count(), 0);
        assert_eq!(
            tiny_cleanup[0],
            HardwareMidiMessage::NoteOff {
                channel: 3,
                pitch: 67,
                velocity: 0,
                sample_offset: 0,
            }
        );

        let report = control.reclaim(
            callback.retire_for_control(),
            device_io.retire_for_control(),
        );
        assert_eq!(report.total_reclaimed_blocks, 8);
    }

    #[test]
    fn feedback_guard_engagement_blocks_aliased_route_with_declick() {
        let aliased = HardwareAudioPortRef::new("coreaudio:interface-a", 0).unwrap();
        let endpoints = sample_endpoints_48k();
        let cfg = effect_config(aliased.clone(), aliased.clone(), false);
        let (mut control, mut callback, mut device_io) =
            HardwareLoopbackPair::new(cfg).unwrap().split();

        let in_l = [0.6f32; 64];
        let in_r = [-0.6f32; 64];
        let mut out_l = [0.0f32; 64];
        let mut out_r = [0.0f32; 64];

        let _ = callback.process_effect_block(&in_l, &in_r, &mut out_l, &mut out_r);
        assert!(device_io.process_synthetic_loopback(|s, r| {
            r.left[..s.frame_count].fill(0.6);
            r.right[..s.frame_count].fill(-0.6);
        }));
        let active = callback.process_effect_block(&in_l, &in_r, &mut out_l, &mut out_r);
        assert!(active.received_from_hardware);
        assert!((out_l[63] - 0.6).abs() < 1.0e-5);

        // Enabling feedback guard on aliased send/return immediately blocks & de-clicks.
        let err = control
            .set_feedback_guard(true, 48_000, &endpoints)
            .unwrap_err();
        assert_eq!(
            err,
            HardwareRouteError::FeedbackGuardBlocked {
                port_id: "coreaudio:interface-a".into(),
                channel_pair: 0,
            }
        );
        assert_eq!(
            control.desired_status(),
            HardwareRouteStatus::FeedbackBlocked
        );
        assert_eq!(control.identity().send, aliased);
        assert_eq!(control.identity().return_port, aliased);

        let blocked = callback.process_effect_block(&in_l, &in_r, &mut out_l, &mut out_r);
        assert_eq!(blocked.status, HardwareRouteStatus::FeedbackBlocked);
        assert!(blocked.declick_active);
        assert!(!blocked.sent_to_hardware);
        assert_eq!(out_l[DECLICK_FRAMES - 1], 0.0);
        assert_eq!(out_l[63], 0.0);

        let report = control.reclaim(
            callback.retire_for_control(),
            device_io.retire_for_control(),
        );
        assert_eq!(report.total_reclaimed_blocks, 8);
    }

    #[test]
    fn all_status_and_error_display_strings_are_lowercase() {
        for status in [
            HardwareRouteStatus::Unavailable,
            HardwareRouteStatus::Active,
            HardwareRouteStatus::Disconnected,
            HardwareRouteStatus::FeedbackBlocked,
            HardwareRouteStatus::RateMismatch,
            HardwareRouteStatus::Stopped,
        ] {
            assert_lowercase(&status.to_string());
        }
        let errors = [
            HardwareRouteError::UnassignedSendPort,
            HardwareRouteError::UnassignedReturnPort,
            HardwareRouteError::UnassignedMidiPort,
            HardwareRouteError::InvalidPortRef { role: "send" },
            HardwareRouteError::EndpointMissing {
                role: "return",
                port_id: "coreaudio:box-1".into(),
            },
            HardwareRouteError::ChannelPairOutOfRange {
                role: "send",
                requested: 4,
                available_pairs: 2,
            },
            HardwareRouteError::SampleRateMismatch {
                role: "return",
                expected_hz: 48_000,
                actual_hz: 96_000,
            },
            HardwareRouteError::FeedbackGuardBlocked {
                port_id: "coreaudio:box-1".into(),
                channel_pair: 0,
            },
            HardwareRouteError::InvalidSampleRate(123),
            HardwareRouteError::InvalidBlockFrames(0),
            HardwareRouteError::InvalidSlotCapacity(1),
            HardwareRouteError::InvalidLatencyFrames {
                requested: 99_999,
                max: 48_000,
            },
            HardwareRouteError::InvalidGain(-1.0),
            HardwareRouteError::InvalidDryWet(2.0),
            HardwareRouteError::InvalidCalibrationConfig("bad window"),
            HardwareRouteError::CalibrationRouteUnavailable(HardwareRouteStatus::Disconnected),
            HardwareRouteError::CalibrationNoReturnSignal {
                peak: 0.01,
                threshold: 0.25,
            },
            HardwareRouteError::CalibrationClippedReturn { peak: 1.0 },
            HardwareRouteError::CalibrationAmbiguousPeak {
                primary_frame: 10,
                secondary_frame: 40,
            },
            HardwareRouteError::CalibrationOutOfRange {
                measured_frames: 600,
                max_frames: 512,
            },
            HardwareRouteError::CalibrationIncomplete {
                captured_frames: 32,
                required_frames: 128,
            },
            HardwareRouteError::GenerationExhausted,
        ];
        for err in &errors {
            assert_lowercase(&err.to_string());
        }
    }
}
