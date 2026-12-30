//! Version 1 stores two little-endian f64 time constants in seconds. The
//! follower always reads its owning effect's input. That tap needs no saved ID.
use super::audio_rate::{input_gain, validate_gain};
pub use hex_dsp::EnvelopeAveraging as Averaging;
use hex_lattice::{ModulationSourceId, PreparedModulationSource};
use hex_lattice_contract::{DeviceContractError as Error, DeviceTypeId, NativeDeviceState};

pub const TYPE_ID: DeviceTypeId = DeviceTypeId::from_static("hex.modulator.envelope-follower");
const VERSION: u32 = 1;
const SHAPED: u32 = 2;
const MAX_SECONDS: f64 = 10.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Settings {
    pub attack_seconds: f64,
    pub release_seconds: f64,
    pub gain_millidb: i32,
    pub averaging: Averaging,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            attack_seconds: 0.01,
            release_seconds: 0.1,
            gain_millidb: 0,
            averaging: Averaging::Peak,
        }
    }
}

impl Settings {
    fn validate(self) -> Result<(), Error> {
        validate_gain(self.gain_millidb)?;
        if [self.attack_seconds, self.release_seconds]
            .into_iter()
            .all(|seconds| (0.0..=MAX_SECONDS).contains(&seconds))
        {
            Ok(())
        } else {
            Err(Error::InvalidParameterValue)
        }
    }

    pub fn encode(self) -> Result<NativeDeviceState, Error> {
        self.validate()?;
        let mut payload = Vec::new();
        payload
            .try_reserve_exact(21)
            .map_err(|_| Error::RuntimeAllocation)?;
        payload.extend_from_slice(&self.attack_seconds.to_le_bytes());
        payload.extend_from_slice(&self.release_seconds.to_le_bytes());
        if self.gain_millidb == 0 && self.averaging == Averaging::Peak {
            return NativeDeviceState::new(TYPE_ID, VERSION, payload);
        }
        payload.extend(self.gain_millidb.to_le_bytes());
        payload.push(match self.averaging {
            Averaging::Peak => 0,
            Averaging::Mean => 1,
            Averaging::Rms => 2,
        });
        NativeDeviceState::new(TYPE_ID, SHAPED, payload)
    }

    pub fn decode(state: &NativeDeviceState) -> Result<Self, Error> {
        if state.type_id() != TYPE_ID {
            return Err(Error::WrongDeviceType);
        }
        state.require_asset_free_processing()?;
        if state.input_gain_millidb() != 0 || state.output_gain_millidb() != 0 {
            return Err(Error::MalformedState);
        }
        let (times, tail) = state
            .payload()
            .split_first_chunk::<16>()
            .ok_or(Error::MalformedState)?;
        let (gain_millidb, averaging) = match (state.state_version(), tail) {
            (VERSION, []) => (0, Averaging::Peak),
            (SHAPED, &[a, b, c, d, mode]) => (
                i32::from_le_bytes([a, b, c, d]),
                match mode {
                    0 => Averaging::Peak,
                    1 => Averaging::Mean,
                    2 => Averaging::Rms,
                    _ => return Err(Error::MalformedState),
                },
            ),
            _ => return Err(Error::MalformedState),
        };
        let settings = Self {
            attack_seconds: f64::from_le_bytes(
                times[..8].try_into().map_err(|_| Error::MalformedState)?,
            ),
            release_seconds: f64::from_le_bytes(
                times[8..].try_into().map_err(|_| Error::MalformedState)?,
            ),
            gain_millidb,
            averaging,
        };
        settings.validate()?;
        Ok(settings)
    }

    pub fn prepare(
        self,
        id: ModulationSourceId,
        sample_rate: u32,
    ) -> Result<PreparedModulationSource, Error> {
        self.validate()?;
        PreparedModulationSource::envelope_follower_with_input(
            id,
            sample_rate,
            self.attack_seconds,
            self.release_seconds,
            input_gain(self.gain_millidb),
            self.averaging,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn follower_codec_preserves_distinct_time_constants_and_refuses_invalid_values() {
        let settings = Settings {
            attack_seconds: 0.0,
            release_seconds: 0.025,
            ..Default::default()
        };
        assert_eq!(settings.encode().unwrap().state_version(), VERSION);
        for averaging in [Averaging::Peak, Averaging::Mean, Averaging::Rms] {
            let item = Settings {
                averaging,
                gain_millidb: -1_000,
                ..settings
            };
            let state = item.encode().unwrap();
            assert_eq!(Settings::decode(&state).unwrap(), item);
            let mut payload = state.payload().to_vec();
            payload[20] = 3;
            assert!(
                Settings::decode(&NativeDeviceState::new(TYPE_ID, SHAPED, payload).unwrap())
                    .is_err()
            );
        }
        assert_eq!(
            Settings::decode(&settings.encode().unwrap()).unwrap(),
            settings
        );
        assert!(
            Settings {
                attack_seconds: -1.0,
                ..settings
            }
            .encode()
            .is_err()
        );
        assert!(
            Settings {
                release_seconds: f64::NAN,
                ..settings
            }
            .encode()
            .is_err()
        );
        assert!(
            Settings::decode(&NativeDeviceState::new(TYPE_ID, VERSION, vec![0; 17]).unwrap())
                .is_err()
        );
    }
}
