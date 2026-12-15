//! Signed host hardware configurations. These kinds exist only in the archive
//! format. They never negotiate a processor ABI or supply executable modules.
use super::{PackageInstallError, PackageManifest};
use hex_lattice_contract::{HardwareAudioPortRef, HardwareMidiPortRef, MAX_HARDWARE_LATENCY_MS};

pub const DEVICE_KIND_EXTERNAL_AUDIO: u32 = 4;
pub const DEVICE_KIND_EXTERNAL_INSTRUMENT: u32 = 5;

pub(super) fn is_profile(kind: u32) -> bool {
    matches!(
        kind,
        DEVICE_KIND_EXTERNAL_AUDIO | DEVICE_KIND_EXTERNAL_INSTRUMENT
    )
}

#[derive(Clone, Debug, PartialEq, serde::Deserialize)]
#[serde(tag = "device", rename_all = "snake_case", deny_unknown_fields)]
pub enum HardwareProfile {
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
) -> Result<HardwareProfile, PackageInstallError> {
    let invalid = || PackageInstallError::InvalidManifest("invalid hardware profile");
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
    let profile: HardwareProfile = serde_json::from_slice(bytes).map_err(|_| invalid())?;
    let gain = -60.0..=12.0;
    let latency = 0.0..=MAX_HARDWARE_LATENCY_MS;
    let valid = match &profile {
        HardwareProfile::ExternalAudio {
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
        HardwareProfile::ExternalInstrument {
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
