//! Hardware route admission and latency accounting.

use super::types::{
    HardwareEndpointDescriptor, HardwareRouteError, HardwareRouteIdentity, HardwareRouteMode,
};
use hex_lattice_contract::{
    HardwareAudioPortRef, HardwareMidiPortRef, MAX_HARDWARE_LATENCY_MS, hardware_latency_frames,
    hardware_ports_alias, is_supported_device_sample_rate,
};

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
