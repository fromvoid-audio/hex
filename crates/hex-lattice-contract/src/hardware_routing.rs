//! Pure validated hardware audio/MIDI routing references and latency helpers.
//!
//! Empty `port_id` explicitly represents an unassigned or unavailable hardware
//! endpoint and never binds silently by device index.

use crate::{DeviceContractError, DeviceTypeId, is_supported_device_sample_rate};

/// Built-in device type identifier for External Audio Effect.
pub const EXTERNAL_AUDIO_EFFECT_TYPE_ID: DeviceTypeId =
    DeviceTypeId::from_static("hex.external_audio_effect");

/// Built-in device type identifier for External Instrument.
pub const EXTERNAL_INSTRUMENT_TYPE_ID: DeviceTypeId =
    DeviceTypeId::from_static("hex.external_instrument");

/// Maximum UTF-8 byte length for a persisted hardware audio or MIDI port ID.
pub const MAX_HARDWARE_PORT_ID_BYTES: usize = 128;

/// Maximum zero-based stereo channel pair (`0..=31`, corresponding to channels 1..=64).
pub const MAX_HARDWARE_CHANNEL_PAIR: u8 = 31;

/// Maximum declared round-trip hardware latency in milliseconds (`0.0..=1000.0`).
pub const MAX_HARDWARE_LATENCY_MS: f32 = 1_000.0;

/// Validate a persisted hardware port identifier.
///
/// An empty string explicitly represents an unassigned or unavailable endpoint.
/// Non-empty identifiers must be at most [`MAX_HARDWARE_PORT_ID_BYTES`] UTF-8
/// bytes and contain no NUL or control characters.
pub fn validate_hardware_port_id(port_id: &str) -> Result<(), DeviceContractError> {
    if port_id.len() > MAX_HARDWARE_PORT_ID_BYTES {
        return Err(DeviceContractError::InvalidParameterValue);
    }
    if port_id.chars().any(|ch| ch == '\0' || ch.is_control()) {
        return Err(DeviceContractError::InvalidParameterValue);
    }
    Ok(())
}

/// Persisted stereo hardware audio endpoint reference.
///
/// An empty `port_id` explicitly marks the endpoint as unassigned/unavailable;
/// consumers must never fall back silently to a positional device index.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HardwareAudioPortRef {
    pub port_id: String,
    pub channel_pair: u8,
}

impl HardwareAudioPortRef {
    /// Construct an explicitly unassigned audio endpoint reference.
    pub fn unassigned() -> Self {
        Self {
            port_id: String::new(),
            channel_pair: 0,
        }
    }

    /// Construct and validate a hardware audio endpoint reference.
    pub fn new(port_id: impl Into<String>, channel_pair: u8) -> Result<Self, DeviceContractError> {
        let candidate = Self {
            port_id: port_id.into(),
            channel_pair,
        };
        candidate.validate()?;
        Ok(candidate)
    }

    /// Returns `true` when a non-empty hardware port identifier is authored.
    pub fn is_assigned(&self) -> bool {
        !self.port_id.is_empty()
    }

    /// Validate port identifier bounds/characters and stereo channel-pair range.
    pub fn validate(&self) -> Result<(), DeviceContractError> {
        validate_hardware_port_id(&self.port_id)?;
        if self.channel_pair > MAX_HARDWARE_CHANNEL_PAIR {
            return Err(DeviceContractError::InvalidParameterValue);
        }
        Ok(())
    }
}

/// Persisted hardware MIDI endpoint reference (`channel` in `1..=16`).
///
/// An empty `port_id` explicitly marks the MIDI endpoint as unassigned/unavailable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HardwareMidiPortRef {
    pub port_id: String,
    pub channel: u8,
}

impl Default for HardwareMidiPortRef {
    fn default() -> Self {
        Self::unassigned()
    }
}

impl HardwareMidiPortRef {
    /// Construct an explicitly unassigned MIDI endpoint reference on channel 1.
    pub fn unassigned() -> Self {
        Self {
            port_id: String::new(),
            channel: 1,
        }
    }

    /// Construct and validate a hardware MIDI endpoint reference.
    pub fn new(port_id: impl Into<String>, channel: u8) -> Result<Self, DeviceContractError> {
        let candidate = Self {
            port_id: port_id.into(),
            channel,
        };
        candidate.validate()?;
        Ok(candidate)
    }

    /// Returns `true` when a non-empty hardware MIDI port identifier is authored.
    pub fn is_assigned(&self) -> bool {
        !self.port_id.is_empty()
    }

    /// Validate port identifier bounds/characters and 1-based MIDI channel (`1..=16`).
    pub fn validate(&self) -> Result<(), DeviceContractError> {
        validate_hardware_port_id(&self.port_id)?;
        if !(1..=16).contains(&self.channel) {
            return Err(DeviceContractError::InvalidParameterValue);
        }
        Ok(())
    }
}

/// Convert a declared hardware latency in milliseconds to rounded frames at `sample_rate`.
///
/// Rejects non-finite values, negative values, values above [`MAX_HARDWARE_LATENCY_MS`],
/// and unsupported device sample rates.
pub fn hardware_latency_frames(
    latency_ms: f32,
    sample_rate: u32,
) -> Result<u32, DeviceContractError> {
    if !is_supported_device_sample_rate(sample_rate)
        || !latency_ms.is_finite()
        || !(0.0..=MAX_HARDWARE_LATENCY_MS).contains(&latency_ms)
    {
        return Err(DeviceContractError::InvalidParameterValue);
    }
    let frames = (f64::from(latency_ms) * f64::from(sample_rate) / 1_000.0).round();
    if !frames.is_finite() || frames < 0.0 || frames > f64::from(u32::MAX) {
        return Err(DeviceContractError::InvalidParameterValue);
    }
    Ok(frames as u32)
}

/// Returns `true` iff both hardware audio references are assigned to the exact
/// same port identifier and stereo channel pair (direct feedback-loop hazard).
pub fn hardware_ports_alias(send: &HardwareAudioPortRef, ret: &HardwareAudioPortRef) -> bool {
    !send.port_id.is_empty()
        && !ret.port_id.is_empty()
        && send.port_id == ret.port_id
        && send.channel_pair == ret.channel_pair
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn external_hardware_type_ids_are_valid() {
        assert_eq!(
            EXTERNAL_AUDIO_EFFECT_TYPE_ID.as_str(),
            Ok("hex.external_audio_effect")
        );
        assert_eq!(
            EXTERNAL_INSTRUMENT_TYPE_ID.as_str(),
            Ok("hex.external_instrument")
        );
        assert!(EXTERNAL_AUDIO_EFFECT_TYPE_ID.validate().is_ok());
        assert!(EXTERNAL_INSTRUMENT_TYPE_ID.validate().is_ok());
    }

    #[test]
    fn hardware_audio_port_validation_bounds_and_unassigned() {
        let unassigned = HardwareAudioPortRef::unassigned();
        assert!(!unassigned.is_assigned());
        assert!(unassigned.validate().is_ok());

        let max_id = "a".repeat(MAX_HARDWARE_PORT_ID_BYTES);
        let valid = HardwareAudioPortRef::new(max_id, MAX_HARDWARE_CHANNEL_PAIR).unwrap();
        assert!(valid.is_assigned());
        assert_eq!(valid.channel_pair, 31);

        let too_long = "a".repeat(MAX_HARDWARE_PORT_ID_BYTES + 1);
        assert_eq!(
            HardwareAudioPortRef::new(too_long, 0),
            Err(DeviceContractError::InvalidParameterValue)
        );
        assert_eq!(
            HardwareAudioPortRef::new("coreaudio:dev\0x", 0),
            Err(DeviceContractError::InvalidParameterValue)
        );
        assert_eq!(
            HardwareAudioPortRef::new("coreaudio:dev\nx", 0),
            Err(DeviceContractError::InvalidParameterValue)
        );
        assert_eq!(
            HardwareAudioPortRef::new("coreaudio:dev", MAX_HARDWARE_CHANNEL_PAIR + 1),
            Err(DeviceContractError::InvalidParameterValue)
        );
    }

    #[test]
    fn hardware_midi_port_validation_bounds_and_channels() {
        let unassigned = HardwareMidiPortRef::default();
        assert!(!unassigned.is_assigned());
        assert_eq!(unassigned.channel, 1);
        assert!(unassigned.validate().is_ok());

        for ch in 1..=16 {
            assert!(HardwareMidiPortRef::new("coremidi:synth-1", ch).is_ok());
        }
        assert_eq!(
            HardwareMidiPortRef::new("coremidi:synth-1", 0),
            Err(DeviceContractError::InvalidParameterValue)
        );
        assert_eq!(
            HardwareMidiPortRef::new("coremidi:synth-1", 17),
            Err(DeviceContractError::InvalidParameterValue)
        );
        assert_eq!(
            HardwareMidiPortRef::new("bad\tport", 1),
            Err(DeviceContractError::InvalidParameterValue)
        );
    }

    #[test]
    fn hardware_latency_frames_conversion_and_validation() {
        assert_eq!(hardware_latency_frames(0.0, 48_000), Ok(0));
        assert_eq!(hardware_latency_frames(10.0, 48_000), Ok(480));
        assert_eq!(hardware_latency_frames(1.0, 44_100), Ok(44));
        assert_eq!(hardware_latency_frames(1_000.0, 192_000), Ok(192_000));

        assert_eq!(
            hardware_latency_frames(-0.1, 48_000),
            Err(DeviceContractError::InvalidParameterValue)
        );
        assert_eq!(
            hardware_latency_frames(1_000.1, 48_000),
            Err(DeviceContractError::InvalidParameterValue)
        );
        assert_eq!(
            hardware_latency_frames(f32::NAN, 48_000),
            Err(DeviceContractError::InvalidParameterValue)
        );
        assert_eq!(
            hardware_latency_frames(f32::INFINITY, 48_000),
            Err(DeviceContractError::InvalidParameterValue)
        );
        assert_eq!(
            hardware_latency_frames(5.0, 0),
            Err(DeviceContractError::InvalidParameterValue)
        );
        assert_eq!(
            hardware_latency_frames(5.0, 384_000),
            Err(DeviceContractError::InvalidParameterValue)
        );
    }

    #[test]
    fn hardware_ports_alias_detects_exact_feedback_hazard_only() {
        let unassigned_a = HardwareAudioPortRef::unassigned();
        let unassigned_b = HardwareAudioPortRef::unassigned();
        assert!(!hardware_ports_alias(&unassigned_a, &unassigned_b));

        let p1_0 = HardwareAudioPortRef::new("coreaudio:interface-a", 0).unwrap();
        let p1_0_dup = HardwareAudioPortRef::new("coreaudio:interface-a", 0).unwrap();
        let p1_1 = HardwareAudioPortRef::new("coreaudio:interface-a", 1).unwrap();
        let p2_0 = HardwareAudioPortRef::new("coreaudio:interface-b", 0).unwrap();

        assert!(hardware_ports_alias(&p1_0, &p1_0_dup));
        assert!(!hardware_ports_alias(&p1_0, &p1_1));
        assert!(!hardware_ports_alias(&p1_0, &p2_0));
        assert!(!hardware_ports_alias(&p1_0, &unassigned_a));
    }
}
