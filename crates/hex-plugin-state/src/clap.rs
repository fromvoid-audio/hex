//! Control-side CLAP opaque state envelope codec inside Hex's generic
//! `NativeDeviceState` (`hex.clap`, state version 1).
//!
//! Layout (`HXCL` v1):
//! - `[0..4]`   magic `b"HXCL"`
//! - `[4]`      platform byte (`1` = macOS arm64; no silent cross-platform coercion)
//! - `[5]`      presence flags (`bit 0` = opaque state stream present)
//! - `[6..8]`   reserved `[0, 0]`
//! - `[8..40]`  executable SHA-256 (32 bytes)
//! - `[40..72]` Info.plist SHA-256 (32 bytes; all-zero when bundle has no Info.plist)
//! - `[72..74]` `plugin_id_len: u16` LE (`1..=MAX_PLUGIN_ID_BYTES`)
//! - `[74..76]` `profile_len: u16` LE (`1..=MAX_PROFILE_BYTES`)
//! - `[76..80]` `state_len: u32` LE (must be `0` when state-present flag is clear)
//! - UTF-8 `plugin_id`, UTF-8 `profile`, then opaque plugin state bytes.
//!
//! Paths are intentionally excluded so moving identical bytes does not alter
//! identity. Unknown future versions, unsupported platforms, and missing
//! binaries remain intact as generic project state and are never reconstructed
//! or silently overwritten.
use hex_lattice_contract::{
    CLAP_DEVICE_TYPE_ID, DeviceTypeId, MAX_STORED_CLAP_DEVICE_STATE_BYTES, NativeDeviceState,
};
use std::fmt;

pub const TYPE_ID: DeviceTypeId = CLAP_DEVICE_TYPE_ID;
pub const STATE_VERSION: u32 = 1;
pub const MAX_ENVELOPE_BYTES: usize = MAX_STORED_CLAP_DEVICE_STATE_BYTES;
pub const MAX_PLUGIN_ID_BYTES: usize = 256;
pub const MAX_PROFILE_BYTES: usize = 128;
const FIXED_HEADER_BYTES: usize = 80;
const PLATFORM_MACOS_ARM64: u8 = 1;
const FLAG_STATE_PRESENT: u8 = 1;

/// Exact copied bundle binary identity (independent of filesystem path).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClapBinaryIdentity {
    pub executable_sha256: [u8; 32],
    pub info_sha256: [u8; 32],
}

/// Stable CLAP module/plugin/profile identity carried inside the state envelope.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClapIdentity<'a> {
    pub plugin_id: &'a str,
    pub profile: &'a str,
    pub binary: ClapBinaryIdentity,
}

/// Borrowed control-side CLAP state projection; opaque bytes are never parsed as DSP.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClapState<'a> {
    pub identity: ClapIdentity<'a>,
    /// `None` = no state captured; `Some(&[])` = actual empty captured stream.
    pub state: Option<&'a [u8]>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClapStateError {
    WrongType,
    UnsupportedVersion(u32),
    UnsupportedPlatform(u8),
    InvalidPluginId,
    InvalidProfile,
    Malformed,
    TooLarge,
    MissingState,
    MissingBinary,
    PluginChanged,
    ProfileChanged,
    BinaryChanged,
}

impl fmt::Display for ClapStateError {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str(match self {
            Self::WrongType => "device is not a clap state envelope",
            Self::UnsupportedVersion(_) => "clap state version is unsupported",
            Self::UnsupportedPlatform(_) => "clap state platform is unsupported",
            Self::InvalidPluginId => "clap plugin identity is invalid",
            Self::InvalidProfile => "clap hosting profile is invalid",
            Self::Malformed => "clap state envelope is malformed",
            Self::TooLarge => "clap state exceeds the bounded capture limit",
            Self::MissingState => "clap opaque state stream is missing",
            Self::MissingBinary => "clap binary or descriptor is unavailable",
            Self::PluginChanged => "clap plugin identity changed",
            Self::ProfileChanged => "clap hosting profile changed",
            Self::BinaryChanged => "clap binary identity changed",
        })
    }
}

impl std::error::Error for ClapStateError {}

fn valid_token(text: &str, max_bytes: usize) -> bool {
    !text.is_empty()
        && text.len() <= max_bytes
        && text.trim() == text
        && !text.bytes().any(|b| b == 0 || b.is_ascii_control())
}

/// Encode a bounded CLAP opaque state envelope without consuming caller buffers on refusal.
pub fn encode(state: ClapState<'_>) -> Result<NativeDeviceState, ClapStateError> {
    if !valid_token(state.identity.plugin_id, MAX_PLUGIN_ID_BYTES) {
        return Err(ClapStateError::InvalidPluginId);
    }
    if !valid_token(state.identity.profile, MAX_PROFILE_BYTES) {
        return Err(ClapStateError::InvalidProfile);
    }
    let chunk = state.state.unwrap_or(&[]);
    let total = FIXED_HEADER_BYTES
        .checked_add(state.identity.plugin_id.len())
        .and_then(|n| n.checked_add(state.identity.profile.len()))
        .and_then(|n| n.checked_add(chunk.len()))
        .ok_or(ClapStateError::TooLarge)?;
    if total > MAX_ENVELOPE_BYTES {
        return Err(ClapStateError::TooLarge);
    }
    let mut payload = Vec::with_capacity(total);
    payload.extend_from_slice(b"HXCL");
    payload.push(PLATFORM_MACOS_ARM64);
    payload.push(if state.state.is_some() {
        FLAG_STATE_PRESENT
    } else {
        0
    });
    payload.extend_from_slice(&[0, 0]);
    payload.extend_from_slice(&state.identity.binary.executable_sha256);
    payload.extend_from_slice(&state.identity.binary.info_sha256);
    payload.extend_from_slice(&(state.identity.plugin_id.len() as u16).to_le_bytes());
    payload.extend_from_slice(&(state.identity.profile.len() as u16).to_le_bytes());
    payload.extend_from_slice(&(chunk.len() as u32).to_le_bytes());
    payload.extend_from_slice(state.identity.plugin_id.as_bytes());
    payload.extend_from_slice(state.identity.profile.as_bytes());
    payload.extend_from_slice(chunk);
    NativeDeviceState::new(TYPE_ID, STATE_VERSION, payload).map_err(|_| ClapStateError::TooLarge)
}

/// Decode without mutating the retained generic envelope. Unknown versions and
/// platforms remain intact for recovery rather than falling back to defaults.
pub fn decode(state: &NativeDeviceState) -> Result<ClapState<'_>, ClapStateError> {
    if state.type_id() != TYPE_ID {
        return Err(ClapStateError::WrongType);
    }
    if state.state_version() != STATE_VERSION {
        return Err(ClapStateError::UnsupportedVersion(state.state_version()));
    }
    let bytes = state.payload();
    if bytes.len() > MAX_ENVELOPE_BYTES {
        return Err(ClapStateError::TooLarge);
    }
    let header = bytes
        .get(..FIXED_HEADER_BYTES)
        .ok_or(ClapStateError::Malformed)?;
    if header.get(..4) != Some(b"HXCL")
        || (header[5] & !FLAG_STATE_PRESENT) != 0
        || header[6..8] != [0, 0]
    {
        return Err(ClapStateError::Malformed);
    }
    if header[4] != PLATFORM_MACOS_ARM64 {
        return Err(ClapStateError::UnsupportedPlatform(header[4]));
    }
    let slice = |range: std::ops::Range<usize>| header.get(range).ok_or(ClapStateError::Malformed);
    let binary = ClapBinaryIdentity {
        executable_sha256: slice(8..40)?
            .try_into()
            .map_err(|_| ClapStateError::Malformed)?,
        info_sha256: slice(40..72)?
            .try_into()
            .map_err(|_| ClapStateError::Malformed)?,
    };
    let plugin_id_len = usize::from(u16::from_le_bytes(
        slice(72..74)?
            .try_into()
            .map_err(|_| ClapStateError::Malformed)?,
    ));
    let profile_len = usize::from(u16::from_le_bytes(
        slice(74..76)?
            .try_into()
            .map_err(|_| ClapStateError::Malformed)?,
    ));
    let state_len = u32::from_le_bytes(
        slice(76..80)?
            .try_into()
            .map_err(|_| ClapStateError::Malformed)?,
    ) as usize;
    let state_present = (header[5] & FLAG_STATE_PRESENT) != 0;
    if !state_present && state_len != 0 {
        return Err(ClapStateError::Malformed);
    }
    let expected_len = FIXED_HEADER_BYTES
        .checked_add(plugin_id_len)
        .and_then(|n| n.checked_add(profile_len))
        .and_then(|n| n.checked_add(state_len))
        .ok_or(ClapStateError::TooLarge)?;
    if expected_len > MAX_ENVELOPE_BYTES {
        return Err(ClapStateError::TooLarge);
    }
    if bytes.len() != expected_len {
        return Err(ClapStateError::Malformed);
    }
    let id_end = FIXED_HEADER_BYTES + plugin_id_len;
    let profile_end = id_end + profile_len;
    let plugin_id = std::str::from_utf8(&bytes[FIXED_HEADER_BYTES..id_end])
        .map_err(|_| ClapStateError::InvalidPluginId)?;
    let profile = std::str::from_utf8(&bytes[id_end..profile_end])
        .map_err(|_| ClapStateError::InvalidProfile)?;
    if !valid_token(plugin_id, MAX_PLUGIN_ID_BYTES) {
        return Err(ClapStateError::InvalidPluginId);
    }
    if !valid_token(profile, MAX_PROFILE_BYTES) {
        return Err(ClapStateError::InvalidProfile);
    }
    Ok(ClapState {
        identity: ClapIdentity {
            plugin_id,
            profile,
            binary,
        },
        state: state_present.then_some(&bytes[profile_end..]),
    })
}

/// Validate a decoded CLAP envelope against an independently resolved current
/// module/descriptor identity on control.
pub fn available<'a>(
    state: &'a NativeDeviceState,
    resolved: Option<&ClapIdentity<'_>>,
) -> Result<ClapState<'a>, ClapStateError> {
    let decoded = decode(state)?;
    if decoded.state.is_none() {
        return Err(ClapStateError::MissingState);
    }
    let resolved = resolved.ok_or(ClapStateError::MissingBinary)?;
    if decoded.identity.plugin_id != resolved.plugin_id {
        return Err(ClapStateError::PluginChanged);
    }
    if decoded.identity.profile != resolved.profile {
        return Err(ClapStateError::ProfileChanged);
    }
    if decoded.identity.binary != resolved.binary {
        return Err(ClapStateError::BinaryChanged);
    }
    Ok(decoded)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_identity() -> ClapIdentity<'static> {
        ClapIdentity {
            plugin_id: "org.hex.controlled.offline-gain",
            profile: "clap-stereo-effect-v1",
            binary: ClapBinaryIdentity {
                executable_sha256: [0x11; 32],
                info_sha256: [0x22; 32],
            },
        }
    }

    #[test]
    fn clap_state_roundtrips_distinguishes_empty_from_missing_and_preserves_host_gains() {
        for chunk in [None, Some(&[][..]), Some(&[1u8, 2, 3, 4][..])] {
            let encoded = encode(ClapState {
                identity: sample_identity(),
                state: chunk,
            })
            .unwrap()
            .with_input_gain_millidb(-1200)
            .unwrap()
            .with_output_gain_millidb(600)
            .unwrap();
            let decoded = decode(&encoded).unwrap();
            assert_eq!(decoded.identity, sample_identity());
            assert_eq!(decoded.state, chunk);
            assert_eq!(encoded.input_gain_millidb(), -1200);
            assert_eq!(encoded.output_gain_millidb(), 600);

            if chunk.is_none() {
                assert_eq!(
                    available(&encoded, Some(&sample_identity())),
                    Err(ClapStateError::MissingState)
                );
            } else {
                assert_eq!(
                    available(&encoded, Some(&sample_identity())).unwrap().state,
                    chunk
                );
                assert_eq!(
                    available(&encoded, None),
                    Err(ClapStateError::MissingBinary)
                );
            }
        }
    }

    #[test]
    fn clap_state_refuses_drift_malformed_future_version_platform_and_oversized() {
        let encoded = encode(ClapState {
            identity: sample_identity(),
            state: Some(b"opaque-v1"),
        })
        .unwrap();

        let mut other_plugin = sample_identity();
        other_plugin.plugin_id = "org.hex.other";
        assert_eq!(
            available(&encoded, Some(&other_plugin)),
            Err(ClapStateError::PluginChanged)
        );

        let mut other_profile = sample_identity();
        other_profile.profile = "clap-instrument-v1";
        assert_eq!(
            available(&encoded, Some(&other_profile)),
            Err(ClapStateError::ProfileChanged)
        );

        let mut other_bin = sample_identity();
        other_bin.binary.executable_sha256[0] ^= 0xff;
        assert_eq!(
            available(&encoded, Some(&other_bin)),
            Err(ClapStateError::BinaryChanged)
        );

        // Unknown future version remains intact as NativeDeviceState and reports UnsupportedVersion.
        let future = NativeDeviceState::new(TYPE_ID, 2, encoded.payload().to_vec()).unwrap();
        assert_eq!(decode(&future), Err(ClapStateError::UnsupportedVersion(2)));

        // Unsupported platform byte.
        let mut bad_platform = encoded.payload().to_vec();
        bad_platform[4] = 2;
        let bad_platform = NativeDeviceState::new(TYPE_ID, 1, bad_platform).unwrap();
        assert_eq!(
            decode(&bad_platform),
            Err(ClapStateError::UnsupportedPlatform(2))
        );

        // Truncated payload.
        let truncated = NativeDeviceState::new(
            TYPE_ID,
            1,
            encoded.payload()[..encoded.payload().len() - 1].to_vec(),
        )
        .unwrap();
        assert_eq!(decode(&truncated), Err(ClapStateError::Malformed));

        // Oversized chunk refused before copying.
        let huge = vec![0u8; MAX_ENVELOPE_BYTES];
        assert_eq!(
            encode(ClapState {
                identity: sample_identity(),
                state: Some(&huge),
            }),
            Err(ClapStateError::TooLarge)
        );

        // Invalid plugin ID / profile rejected.
        let mut blank_id = sample_identity();
        blank_id.plugin_id = "  ";
        assert_eq!(
            encode(ClapState {
                identity: blank_id,
                state: None,
            }),
            Err(ClapStateError::InvalidPluginId)
        );
    }
}
