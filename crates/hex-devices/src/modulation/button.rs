//! A latched switch with optional smoothing on live state changes.
use hex_lattice::{ModulationSourceId, PreparedModulationSource};
use hex_lattice_contract::{DeviceContractError as Error, DeviceTypeId, NativeDeviceState};

pub const TYPE_ID: DeviceTypeId = DeviceTypeId::from_static("hex.modulator.button");
const VERSION: u32 = 1;
const SMOOTHED: u32 = 2;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Settings {
    pub on: bool,
    pub smoothing_micros: u32,
}

fn validate_time(micros: u32) -> Result<(), Error> {
    if micros == 0 || (super::ramp::MIN_MICROS..=super::ramp::MAX_MICROS).contains(&micros) {
        Ok(())
    } else {
        Err(Error::InvalidParameterValue)
    }
}

pub(super) fn encode_switches<const N: usize>(
    ty: DeviceTypeId,
    on: [bool; N],
    micros: u32,
) -> Result<NativeDeviceState, Error> {
    validate_time(micros)?;
    let mut payload = on.map(u8::from).to_vec();
    if micros == 0 {
        return NativeDeviceState::new(ty, VERSION, payload);
    }
    payload.extend_from_slice(&micros.to_le_bytes());
    NativeDeviceState::new(ty, SMOOTHED, payload)
}

pub(super) fn decode_switches<const N: usize>(
    ty: DeviceTypeId,
    state: &NativeDeviceState,
) -> Result<([bool; N], u32), Error> {
    if state.type_id() != ty {
        return Err(Error::WrongDeviceType);
    }
    state.require_asset_free_processing()?;
    if state.input_gain_millidb() != 0 || state.output_gain_millidb() != 0 {
        return Err(Error::MalformedState);
    }
    let (values, time) = state
        .payload()
        .split_first_chunk::<N>()
        .ok_or(Error::MalformedState)?;
    if values.iter().any(|&v| v > 1) {
        return Err(Error::MalformedState);
    }
    let micros = match (state.state_version(), time) {
        (VERSION, []) => 0,
        (SMOOTHED, bytes) => {
            let time = u32::from_le_bytes(bytes.try_into().map_err(|_| Error::MalformedState)?);
            if time == 0 || validate_time(time).is_err() {
                return Err(Error::MalformedState);
            }
            time
        }
        _ => return Err(Error::MalformedState),
    };
    Ok((values.map(|v| v == 1), micros))
}

impl Settings {
    pub fn encode(self) -> Result<NativeDeviceState, Error> {
        encode_switches(TYPE_ID, [self.on], self.smoothing_micros)
    }

    pub fn decode(state: &NativeDeviceState) -> Result<Self, Error> {
        let ([on], smoothing_micros) = decode_switches(TYPE_ID, state)?;
        Ok(Self {
            on,
            smoothing_micros,
        })
    }

    pub(super) fn prepare(
        self,
        id: ModulationSourceId,
        sample_rate: u32,
    ) -> Result<PreparedModulationSource, Error> {
        validate_time(self.smoothing_micros)?;
        let frames = super::ramp::duration_frames(self.smoothing_micros, sample_rate)?;
        PreparedModulationSource::button(id, sample_rate, self.on, frames)
    }
}

/// Binary sources retain their actual zero and one at every assignment.
pub fn uses_identity_range(device_type: DeviceTypeId) -> bool {
    matches!(device_type, TYPE_ID | super::buttons::TYPE_ID)
}

pub fn encode(on: bool) -> Result<NativeDeviceState, Error> {
    Settings {
        on,
        ..Settings::default()
    }
    .encode()
}

pub fn decode(state: &NativeDeviceState) -> Result<bool, Error> {
    Ok(Settings::decode(state)?.on)
}

pub fn prepare(
    state: &NativeDeviceState,
    id: ModulationSourceId,
    sample_rate: u32,
) -> Result<PreparedModulationSource, Error> {
    Settings::decode(state)?.prepare(id, sample_rate)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timed_switches_preserve_legacy_bytes_and_reject_invalid_times() {
        for smoothing_micros in [0, 125, 50_000, 60_000_000] {
            let settings = Settings {
                on: true,
                smoothing_micros,
            };
            let state = settings.encode().unwrap();
            assert_eq!(Settings::decode(&state), Ok(settings));
            if smoothing_micros == 0 {
                assert_eq!(state.payload(), &[1]);
                assert_eq!(state.state_version(), 1);
            }
        }
        for time in [0_u32, 124, 60_000_001] {
            let mut payload = vec![1];
            payload.extend(time.to_le_bytes());
            let state = NativeDeviceState::new(TYPE_ID, SMOOTHED, payload).unwrap();
            assert_eq!(Settings::decode(&state), Err(Error::MalformedState));
        }
    }

    #[test]
    fn button_codec_retains_both_values_and_refuses_noncanonical_bytes() {
        for on in [false, true] {
            assert_eq!(decode(&encode(on).unwrap()), Ok(on));
        }
        for payload in [vec![], vec![2], vec![1, 0]] {
            let malformed = NativeDeviceState::new(TYPE_ID, VERSION, payload).unwrap();
            assert_eq!(decode(&malformed), Err(Error::MalformedState));
        }
    }
}
