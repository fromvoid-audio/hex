//! Stored form of EQ8, the fixed five-bank equalizer that EQ replaced.
//!
//! Hex no longer has the device. Older projects and presets still hold its
//! state, which [`EqState::upgrade_legacy`] reads.
//!
//! [`EqState::upgrade_legacy`]: super::EqState::upgrade_legacy
use super::{MAX_GAIN_DB, MAX_HZ, MAX_OUTPUT_GAIN, MAX_Q, MIN_HZ, MIN_Q};
use hex_lattice_contract::{DeviceContractError, DeviceTypeId, NativeDeviceState};

pub const EQ8_TYPE_ID: DeviceTypeId = DeviceTypeId::from_static("hex.eq8");
pub const BAND_COUNT: usize = 8;
/// Stereo, left, right, mid and side.
pub const BANK_COUNT: usize = 5;
const KIND_COUNT: u8 = 8;
const STATE_VERSION: u32 = 1;
const BAND_BYTES: usize = 14;
const HEADER_BYTES: usize = 5;
const STATE_BYTES: usize = HEADER_BYTES + BANK_COUNT * BAND_COUNT * BAND_BYTES;
const DEFAULT_FREQUENCIES: [f32; BAND_COUNT] = [
    40.0, 100.0, 250.0, 500.0, 1_000.0, 2_500.0, 6_000.0, 12_000.0,
];

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Eq8Band {
    pub enabled: bool,
    /// Bell, low shelf, high shelf, low cut 12 and 48, high cut 12 and 48, notch.
    pub kind: u8,
    pub frequency_hz: f32,
    pub gain_db: f32,
    pub q: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Eq8State {
    /// Stereo, left/right or mid/side, numbered as in EQ.
    pub mode: u8,
    pub output_gain: f32,
    pub banks: [[Eq8Band; BAND_COUNT]; BANK_COUNT],
}

impl Default for Eq8State {
    fn default() -> Self {
        let bank = DEFAULT_FREQUENCIES.map(|frequency_hz| Eq8Band {
            enabled: false,
            kind: 0,
            frequency_hz,
            gain_db: 0.0,
            q: std::f32::consts::FRAC_1_SQRT_2,
        });
        Self {
            mode: 0,
            output_gain: 1.0,
            banks: [bank; BANK_COUNT],
        }
    }
}

impl Eq8State {
    pub fn decode(state: &NativeDeviceState) -> Result<Self, DeviceContractError> {
        if state.type_id() != EQ8_TYPE_ID {
            return Err(DeviceContractError::WrongDeviceType);
        }
        if state.state_version() != STATE_VERSION {
            return Err(DeviceContractError::UnsupportedStateVersion);
        }
        let bytes = state.payload();
        if bytes.len() != STATE_BYTES {
            return Err(DeviceContractError::MalformedState);
        }
        let float = |offset: usize| {
            let mut raw = [0; 4];
            raw.copy_from_slice(&bytes[offset..offset + 4]);
            f32::from_le_bytes(raw)
        };
        let mut result = Self {
            mode: bytes[0],
            output_gain: float(1),
            ..Self::default()
        };
        let bands = result.banks.as_flattened_mut();
        for (band, offset) in bands.iter_mut().zip((HEADER_BYTES..).step_by(BAND_BYTES)) {
            if bytes[offset] > 1 {
                return Err(DeviceContractError::MalformedState);
            }
            *band = Eq8Band {
                enabled: bytes[offset] == 1,
                kind: bytes[offset + 1],
                frequency_hz: float(offset + 2),
                gain_db: float(offset + 6),
                q: float(offset + 10),
            };
        }
        // Every range check also refuses NaN.
        let valid = result.mode <= 2
            && (0.0..=MAX_OUTPUT_GAIN).contains(&result.output_gain)
            && result.banks.as_flattened().iter().all(|band| {
                band.kind < KIND_COUNT
                    && (MIN_HZ..=MAX_HZ).contains(&band.frequency_hz)
                    && (-MAX_GAIN_DB..=MAX_GAIN_DB).contains(&band.gain_db)
                    && (MIN_Q..=MAX_Q).contains(&band.q)
            });
        if valid {
            Ok(result)
        } else {
            Err(DeviceContractError::MalformedState)
        }
    }

    /// The bytes an older project holds, for compatibility fixtures.
    pub fn encode(&self) -> Result<NativeDeviceState, DeviceContractError> {
        let mut bytes = Vec::with_capacity(STATE_BYTES);
        bytes.push(self.mode);
        bytes.extend(self.output_gain.to_le_bytes());
        for band in self.banks.as_flattened() {
            bytes.extend([u8::from(band.enabled), band.kind]);
            bytes.extend(band.frequency_hz.to_le_bytes());
            bytes.extend(band.gain_db.to_le_bytes());
            bytes.extend(band.q.to_le_bytes());
        }
        NativeDeviceState::new(EQ8_TYPE_ID, STATE_VERSION, bytes)
    }
}
