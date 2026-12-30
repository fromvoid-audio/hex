//! Version one stores a power-of-two cycle length (in sixteenth notes)
//! and 65 signed ordinates, including independent start and end levels.
pub use hex_lattice::{
    CURVE_POINTS, CurveOptions as Options, CurveUnit as Unit, LfoTrigger as Trigger,
};
pub use hex_lattice_contract::modulator::CURVE as TYPE_ID;
use hex_lattice_contract::{DeviceContractError as Error, NativeDeviceState};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Settings {
    pub options: Options,
    pub sixteenths: u8,
    pub points: [i8; CURVE_POINTS],
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            options: Options::default(),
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
        self.options.validate()?;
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
        // Keep the original payload for existing beat-synced curves. Extended
        // controls precede the same cycle length and 65 signed ordinates.
        let mut bytes = Vec::with_capacity(CURVE_POINTS + 15);
        let options = self.options;
        let version = if options == Options::default() {
            1
        } else {
            bytes.push(match options.unit {
                Unit::Beats => 0,
                Unit::Hertz => 1,
                Unit::Kilohertz => 2,
                Unit::Pitch => 3,
                Unit::Hold => 4,
            });
            bytes.push(match options.trigger {
                Trigger::Free => 0,
                Trigger::Song => 1,
                Trigger::Note => 2,
                Trigger::RandomNote => 3,
            });
            bytes.push(u8::from(options.positive));
            bytes.push(options.swing_percent);
            bytes.extend_from_slice(&options.phase_tenths.to_le_bytes());
            bytes.extend_from_slice(&options.rate_milli.to_le_bytes());
            bytes.extend_from_slice(&options.smoothing_micros.to_le_bytes());
            2
        };
        bytes.push(self.sixteenths);
        bytes.extend(self.points.map(|v| v as u8));
        NativeDeviceState::new(TYPE_ID, version, bytes)
    }

    pub fn decode(state: &NativeDeviceState) -> Result<Self, Error> {
        if state.type_id() != TYPE_ID {
            return Err(Error::WrongDeviceType);
        }
        state.require_asset_free_processing()?;
        if state.input_gain_millidb() != 0 || state.output_gain_millidb() != 0 {
            return Err(Error::MalformedState);
        }
        let (options, payload) = match state.state_version() {
            1 => (Options::default(), state.payload()),
            2 => {
                let (header, payload) = state
                    .payload()
                    .split_at_checked(14)
                    .ok_or(Error::MalformedState)?;
                let [
                    unit,
                    trigger,
                    positive,
                    swing_percent,
                    lo,
                    hi,
                    a,
                    b,
                    c,
                    d,
                    e,
                    f,
                    g,
                    h,
                ] = *header
                else {
                    return Err(Error::MalformedState);
                };
                let options = Options {
                    unit: match unit {
                        0 => Unit::Beats,
                        1 => Unit::Hertz,
                        2 => Unit::Kilohertz,
                        3 => Unit::Pitch,
                        4 => Unit::Hold,
                        _ => return Err(Error::MalformedState),
                    },
                    trigger: match trigger {
                        0 => Trigger::Free,
                        1 => Trigger::Song,
                        2 => Trigger::Note,
                        3 => Trigger::RandomNote,
                        _ => return Err(Error::MalformedState),
                    },
                    positive: match positive {
                        0 => false,
                        1 => true,
                        _ => return Err(Error::MalformedState),
                    },
                    swing_percent,
                    phase_tenths: u16::from_le_bytes([lo, hi]),
                    rate_milli: u32::from_le_bytes([a, b, c, d]),
                    smoothing_micros: u32::from_le_bytes([e, f, g, h]),
                };
                (options, payload)
            }
            _ => return Err(Error::MalformedState),
        };
        let [sixteenths, points @ ..] = payload else {
            return Err(Error::MalformedState);
        };
        let points: [u8; CURVE_POINTS] = points.try_into().map_err(|_| Error::MalformedState)?;
        let settings = Self {
            options,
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
    fn extended_curves_keep_their_controls_and_reject_invalid_timing_pairs() {
        for (unit, trigger) in [
            (Unit::Beats, Trigger::Song),
            (Unit::Beats, Trigger::Free),
            (Unit::Kilohertz, Trigger::Note),
            (Unit::Hertz, Trigger::Song),
            (Unit::Pitch, Trigger::RandomNote),
            (Unit::Hold, Trigger::Free),
        ] {
            let settings = Settings {
                options: Options {
                    unit,
                    trigger,
                    positive: true,
                    rate_milli: 1234,
                    phase_tenths: 2765,
                    smoothing_micros: 13333,
                    swing_percent: if unit == Unit::Beats && trigger == Trigger::Song {
                        42
                    } else {
                        0
                    },
                },
                ..Default::default()
            };
            let state = settings.encode().unwrap();
            assert_eq!(state.state_version(), 2);
            assert_eq!(Settings::decode(&state).unwrap(), settings);
            for (index, value) in [(0, 5), (1, 4), (2, 2), (3, 101), (5, 255), (9, 2), (13, 1)] {
                let mut bytes = state.payload().to_vec();
                bytes[index] = value;
                assert!(
                    Settings::decode(&NativeDeviceState::new(TYPE_ID, 2, bytes).unwrap()).is_err()
                );
            }
        }
        let mut settings = Settings::default();
        assert_eq!(settings.encode().unwrap().state_version(), 1);
        for unit in [Unit::Pitch, Unit::Hold] {
            settings.options.unit = unit;
            assert!(settings.encode().is_err());
        }
    }

    #[test]
    fn signed_curve_round_trips_and_rejects_bad_payloads() {
        let settings = Settings {
            options: Options::default(),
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
