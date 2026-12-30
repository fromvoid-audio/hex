//! Two independent Boolean controls. Version 1 stores their canonical 0/1
//! bytes in output order. Each held source uses identity range transfer.
use hex_lattice::{ModulationSourceId, PreparedModulationSource};
use hex_lattice_contract::{
    DeviceContractError as Error, DeviceTypeId, ModulationOutputId, NativeDeviceState,
};

pub const TYPE_ID: DeviceTypeId = DeviceTypeId::from_static("hex.modulator.buttons");
pub const OUTPUT_COUNT: usize = 2;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Settings {
    pub on: [bool; OUTPUT_COUNT],
    pub smoothing_micros: u32,
}

pub fn index_for_output(output: ModulationOutputId) -> Option<usize> {
    let index = (output.value() - 1) as usize;
    (index < OUTPUT_COUNT).then_some(index)
}

impl Settings {
    pub fn encode(self) -> Result<NativeDeviceState, Error> {
        super::button::encode_switches(TYPE_ID, self.on, self.smoothing_micros)
    }

    pub fn decode(state: &NativeDeviceState) -> Result<Self, Error> {
        let (on, smoothing_micros) = super::button::decode_switches(TYPE_ID, state)?;
        Ok(Self {
            on,
            smoothing_micros,
        })
    }

    pub fn prepare(
        self,
        id: ModulationSourceId,
        sample_rate: u32,
        output: ModulationOutputId,
    ) -> Result<PreparedModulationSource, Error> {
        let index = index_for_output(output).ok_or(Error::InvalidId)?;
        Ok(super::button::Settings {
            on: self.on[index],
            smoothing_micros: self.smoothing_micros,
        }
        .prepare(id, sample_rate)?
        .with_output(output))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_switch_bytes_are_independent_and_canonical() {
        for on in [[false, false], [false, true], [true, false], [true, true]] {
            for smoothing_micros in [0, 1000] {
                let settings = Settings {
                    on,
                    smoothing_micros,
                };
                assert_eq!(Settings::decode(&settings.encode().unwrap()), Ok(settings));
            }
        }
        for payload in [vec![0], vec![2, 0], vec![0, 2], vec![1, 0, 0]] {
            let invalid = NativeDeviceState::new(TYPE_ID, 1, payload).unwrap();
            assert_eq!(Settings::decode(&invalid), Err(Error::MalformedState));
        }
        let id = ModulationSourceId::new(1).unwrap();
        assert_eq!(
            Settings::default()
                .prepare(id, 48_000, ModulationOutputId::new(3).unwrap())
                .unwrap_err(),
            Error::InvalidId,
        );
    }
}
