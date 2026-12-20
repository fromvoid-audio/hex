//! Version one stores a power-of-two cycle length (in sixteenth notes)
//! and 65 signed ordinates, including independent start and end levels.
pub use hex_lattice::CURVE_POINTS;
pub use hex_lattice_contract::modulator::CURVE as TYPE_ID;
use hex_lattice_contract::{DeviceContractError as Error, NativeDeviceState};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Settings {
    pub sixteenths: u8,
    pub points: [i8; CURVE_POINTS],
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            sixteenths: 4,
            points: std::array::from_fn(|i| {
                // Ramp into the next downbeat instead of jumping at wrap.
                if i == CURVE_POINTS - 1 {
                    return -127;
                }
                let t = (i as f32 / 32.0).min(1.0);
                (-127.0 * (1.0 - t).powi(3)).round() as i8
            }),
        }
    }
}

impl Settings {
    fn validate(&self) -> Result<(), Error> {
        if !self.sixteenths.is_power_of_two()
            || self.sixteenths > 64
            || self.points.contains(&i8::MIN)
        {
            return Err(Error::InvalidParameterValue);
        }
        Ok(())
    }

    pub fn encode(&self) -> Result<NativeDeviceState, Error> {
        self.validate()?;
        let mut bytes = Vec::with_capacity(CURVE_POINTS + 1);
        bytes.push(self.sixteenths);
        bytes.extend(self.points.map(|v| v as u8));
        NativeDeviceState::new(TYPE_ID, 1, bytes)
    }

    pub fn decode(state: &NativeDeviceState) -> Result<Self, Error> {
        if state.type_id() != TYPE_ID {
            return Err(Error::WrongDeviceType);
        }
        state.require_asset_free_processing()?;
        if state.state_version() != 1
            || state.input_gain_millidb() != 0
            || state.output_gain_millidb() != 0
        {
            return Err(Error::MalformedState);
        }
        let [sixteenths, points @ ..] = state.payload() else {
            return Err(Error::MalformedState);
        };
        let points: [u8; CURVE_POINTS] = points.try_into().map_err(|_| Error::MalformedState)?;
        let settings = Self {
            sixteenths: *sixteenths,
            points: points.map(|v| v as i8),
        };
        settings.validate()?;
        Ok(settings)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn signed_curve_round_trips_and_rejects_bad_payloads() {
        let settings = Settings {
            sixteenths: 64,
            points: std::array::from_fn(|i| i as i8 - 32),
        };
        let state = settings.encode().unwrap();
        assert_eq!(Settings::decode(&state).unwrap(), settings);
        for (index, value) in [(0, 0), (0, 3), (0, 128), (1, 128)] {
            let mut bytes = state.payload().to_vec();
            bytes[index] = value;
            assert!(Settings::decode(&NativeDeviceState::new(TYPE_ID, 1, bytes).unwrap()).is_err());
        }
        for (version, len) in [(1, CURVE_POINTS), (2, CURVE_POINTS + 1)] {
            assert!(
                Settings::decode(
                    &NativeDeviceState::new(TYPE_ID, version, state.payload()[..len].to_vec())
                        .unwrap()
                )
                .is_err()
            );
        }
    }
}
