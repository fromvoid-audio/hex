//! A signed pre-device stereo tap. The default still uses the empty v1 payload.
use hex_lattice::{ModulationSourceId, PreparedModulationSource};
use hex_lattice_contract::{DeviceContractError as Error, DeviceTypeId, NativeDeviceState};

pub const TYPE_ID: DeviceTypeId = DeviceTypeId::from_static("hex.modulator.audio-rate");
const VERSION: u32 = 1;
const SHAPED: u32 = 2;
pub const MAX_GAIN_MILLIDB: i32 = 36_000;
pub const MIN_HZ: u16 = 20;
pub const MAX_HZ: u16 = 20_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Settings {
    pub gain_millidb: i32,
    pub cutoff_hz: u16,
    pub low_pass: bool,
    pub rectify: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            gain_millidb: 0,
            cutoff_hz: 1000,
            low_pass: false,
            rectify: false,
        }
    }
}

pub(super) fn validate_gain(millidb: i32) -> Result<(), Error> {
    if !(-MAX_GAIN_MILLIDB..=MAX_GAIN_MILLIDB).contains(&millidb) {
        return Err(Error::InvalidParameterValue);
    }
    Ok(())
}

pub(super) fn input_gain(millidb: i32) -> f64 {
    10.0_f64.powf(f64::from(millidb) / 20_000.0)
}

impl Settings {
    fn validate(self) -> Result<(), Error> {
        if !(MIN_HZ..=MAX_HZ).contains(&self.cutoff_hz) {
            return Err(Error::InvalidParameterValue);
        }
        validate_gain(self.gain_millidb)
    }

    pub fn encode(self) -> Result<NativeDeviceState, Error> {
        self.validate()?;
        if self == Self::default() {
            return default_state();
        }
        let mut bytes = self.gain_millidb.to_le_bytes().to_vec();
        bytes.extend(self.cutoff_hz.to_le_bytes());
        bytes.extend([u8::from(self.low_pass), u8::from(self.rectify)]);
        NativeDeviceState::new(TYPE_ID, SHAPED, bytes)
    }

    pub fn decode(state: &NativeDeviceState) -> Result<Self, Error> {
        if state.type_id() != TYPE_ID {
            return Err(Error::WrongDeviceType);
        }
        state.require_asset_free_processing()?;
        if state.input_gain_millidb() != 0 || state.output_gain_millidb() != 0 {
            return Err(Error::MalformedState);
        }
        match (state.state_version(), state.payload()) {
            (VERSION, []) => Ok(Self::default()),
            (SHAPED, &[a, b, c, d, lo, hi, low_pass @ 0..=1, rectify @ 0..=1]) => {
                let settings = Self {
                    gain_millidb: i32::from_le_bytes([a, b, c, d]),
                    cutoff_hz: u16::from_le_bytes([lo, hi]),
                    low_pass: low_pass == 1,
                    rectify: rectify == 1,
                };
                settings.validate()?;
                Ok(settings)
            }
            _ => Err(Error::MalformedState),
        }
    }
}

pub fn default_state() -> Result<NativeDeviceState, Error> {
    NativeDeviceState::new(TYPE_ID, VERSION, Vec::new())
}

pub fn prepare(
    state: &NativeDeviceState,
    id: ModulationSourceId,
    sample_rate: u32,
) -> Result<PreparedModulationSource, Error> {
    let settings = Settings::decode(state)?;
    PreparedModulationSource::audio_rate_with_input(
        id,
        sample_rate,
        input_gain(settings.gain_millidb),
        settings.low_pass.then_some(settings.cutoff_hz),
        settings.rectify,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shaped_audio_rate_round_trips_and_rejects_bad_flags_and_ranges() {
        let settings = Settings {
            gain_millidb: -9_500,
            cutoff_hz: 12_345,
            low_pass: true,
            rectify: true,
        };
        let state = settings.encode().unwrap();
        assert_eq!(Settings::decode(&state).unwrap(), settings);
        assert_eq!(
            Settings::default().encode().unwrap(),
            default_state().unwrap()
        );
        for index in [6, 7] {
            let mut payload = state.payload().to_vec();
            payload[index] = 2;
            assert!(
                Settings::decode(&NativeDeviceState::new(TYPE_ID, SHAPED, payload).unwrap())
                    .is_err()
            );
        }
        assert!(
            Settings {
                cutoff_hz: 0,
                ..settings
            }
            .encode()
            .is_err()
        );
        assert!(
            Settings {
                gain_millidb: 36_001,
                ..settings
            }
            .encode()
            .is_err()
        );
    }

    #[test]
    fn audio_rate_provider_accepts_the_asset_free_v1_empty_state_and_rejects_malformed_states() {
        let id = ModulationSourceId::new(1).unwrap();
        let state = default_state().unwrap();
        assert!(prepare(&state, id, 48_000).is_ok());
        assert!(prepare(&state, id, 0).is_err());
        for state in [
            NativeDeviceState::new(TYPE_ID, 2, vec![]).unwrap(),
            NativeDeviceState::new(TYPE_ID, VERSION, vec![0]).unwrap(),
            super::super::macro_value::Settings::default()
                .encode()
                .unwrap(),
        ] {
            assert!(prepare(&state, id, 48_000).is_err());
        }
    }
}
