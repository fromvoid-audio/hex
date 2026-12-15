//! Signed host device configurations. These kinds exist only in the archive
//! format. They never negotiate a processor ABI or supply executable modules.
use super::{PackageInstallError, PackageManifest};
use hex_lattice_contract::{HardwareAudioPortRef, HardwareMidiPortRef, MAX_HARDWARE_LATENCY_MS};

pub const DEVICE_KIND_EXTERNAL_AUDIO: u32 = 4;
pub const DEVICE_KIND_EXTERNAL_INSTRUMENT: u32 = 5;
pub const DEVICE_KIND_DRUM_RACK: u32 = 6;
pub const DEVICE_KIND_MIDI_RACK: u32 = 7;
pub const DEVICE_KIND_MODULATOR: u32 = 8;

// Bound the cost of constructing and validating child defaults on activation.
// Empty slots are cheap and may span the entire MIDI note range.
const MAX_POPULATED_PADS: usize = 16;
const MAX_PROFILE_EFFECTS: usize = 16;

#[derive(Clone, Debug, PartialEq, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DrumPadProfile {
    pub instrument: String,
    pub play_note: u8,
    pub effects: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MidiBranchProfile {
    pub processor: Option<String>,
    pub bypassed: bool,
}

pub(super) fn is_profile(kind: u32) -> bool {
    matches!(
        kind,
        DEVICE_KIND_EXTERNAL_AUDIO
            | DEVICE_KIND_EXTERNAL_INSTRUMENT
            | DEVICE_KIND_DRUM_RACK
            | DEVICE_KIND_MIDI_RACK
            | DEVICE_KIND_MODULATOR
    )
}

#[derive(Clone, Debug, PartialEq, serde::Deserialize)]
#[serde(tag = "device", rename_all = "snake_case", deny_unknown_fields)]
pub enum HostProfile {
    Modulator {
        source: super::modulator::ModulatorProfile,
    },
    DrumRack {
        base_note: u8,
        pads: Vec<Option<DrumPadProfile>>,
    },
    MidiRack {
        branches: [MidiBranchProfile; 2],
    },
    ExternalAudio {
        send_port: String,
        send_pair: u8,
        return_port: String,
        return_pair: u8,
        send_gain_db: f32,
        return_gain_db: f32,
        dry_wet: f32,
        hardware_latency_ms: f32,
        latency_compensation_enabled: bool,
    },
    ExternalInstrument {
        midi_port: String,
        midi_channel: u8,
        program_change: Option<u8>,
        bank_msb: Option<u8>,
        bank_lsb: Option<u8>,
        return_port: String,
        return_pair: u8,
        gain_db: f32,
        hardware_latency_ms: f32,
        latency_compensation_enabled: bool,
    },
}

pub(super) fn parse(
    manifest: &PackageManifest,
    bytes: &[u8],
) -> Result<HostProfile, PackageInstallError> {
    let invalid = || {
        PackageInstallError::InvalidManifest(match manifest.device_kind {
            DEVICE_KIND_DRUM_RACK | DEVICE_KIND_MIDI_RACK => "invalid rack profile",
            DEVICE_KIND_MODULATOR => "invalid modulator profile",
            _ => "invalid hardware profile",
        })
    };
    if bytes.len() > 4096
        || manifest.content_digests.len() != 1
        || manifest.native_module_path != "host/device.json"
        || manifest.capabilities != 0
        || manifest.state_version != 1
        || manifest.ui_version != 1
        || manifest.ui_schema_path.is_some()
        || !manifest.native_dependencies.is_empty()
        || !manifest.presets.is_empty()
        || !manifest.assets.is_empty()
    {
        return Err(invalid());
    }
    let profile: HostProfile = serde_json::from_slice(bytes).map_err(|_| invalid())?;
    let gain = -60.0..=12.0;
    let latency = 0.0..=MAX_HARDWARE_LATENCY_MS;
    let valid_id = |id: &str| hex_lattice_contract::DeviceTypeId::new(id).is_ok();
    let valid = match &profile {
        HostProfile::Modulator { .. } => manifest.device_kind == DEVICE_KIND_MODULATOR,
        HostProfile::DrumRack { base_note, pads } => {
            manifest.device_kind == DEVICE_KIND_DRUM_RACK
                && !pads.is_empty()
                && usize::from(*base_note) + pads.len() <= 128
                && pads.iter().flatten().count() <= MAX_POPULATED_PADS
                && pads
                    .iter()
                    .flatten()
                    .map(|p| p.effects.len())
                    .sum::<usize>()
                    <= MAX_PROFILE_EFFECTS
                && pads.iter().flatten().all(|pad| {
                    pad.play_note <= 127
                        && valid_id(&pad.instrument)
                        && pad.effects.len() <= 8
                        && pad.effects.iter().all(|id| valid_id(id))
                })
        }
        HostProfile::MidiRack { branches } => {
            manifest.device_kind == DEVICE_KIND_MIDI_RACK
                && branches
                    .iter()
                    .all(|branch| branch.processor.as_deref().is_none_or(valid_id))
        }
        HostProfile::ExternalAudio {
            send_port,
            send_pair,
            return_port,
            return_pair,
            send_gain_db,
            return_gain_db,
            dry_wet,
            hardware_latency_ms,
            ..
        } => {
            manifest.device_kind == DEVICE_KIND_EXTERNAL_AUDIO
                && HardwareAudioPortRef::new(send_port, *send_pair).is_ok()
                && HardwareAudioPortRef::new(return_port, *return_pair).is_ok()
                && gain.contains(send_gain_db)
                && gain.contains(return_gain_db)
                && (0.0..=1.0).contains(dry_wet)
                && latency.contains(hardware_latency_ms)
        }
        HostProfile::ExternalInstrument {
            midi_port,
            midi_channel,
            program_change,
            bank_msb,
            bank_lsb,
            return_port,
            return_pair,
            gain_db,
            hardware_latency_ms,
            ..
        } => {
            manifest.device_kind == DEVICE_KIND_EXTERNAL_INSTRUMENT
                && HardwareMidiPortRef::new(midi_port, *midi_channel).is_ok()
                && HardwareAudioPortRef::new(return_port, *return_pair).is_ok()
                && [program_change, bank_msb, bank_lsb]
                    .into_iter()
                    .all(|v| v.is_none_or(|x| x <= 127))
                && gain.contains(gain_db)
                && latency.contains(hardware_latency_ms)
        }
    };
    valid.then_some(profile).ok_or_else(invalid)
}
