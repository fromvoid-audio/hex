//! An EQ with bands at fixed addresses, for tests of any stateful effect.
use super::{
    EqState, NodeParameter,
    eq8::{BAND_COUNT, Eq8State},
};
use hex_lattice_contract::{NativeDeviceState, ParameterId};

pub use super::{MODE, OUTPUT_GAIN};

/// Forty bells that are switched off: eight for each of stereo, left, right,
/// mid and side.
pub fn banded_state() -> NativeDeviceState {
    Eq8State::default()
        .encode()
        .and_then(|state| EqState::upgrade_legacy(&state, 1))
        .and_then(|state| state.encode())
        .expect("default bands are valid")
}

const fn address(bank: usize, band: usize, field: NodeParameter) -> ParameterId {
    let node = (bank * BAND_COUNT + band + 1) as u32;
    ParameterId::from_static(1000 + node * 8 + field as u32)
}
pub const fn enabled(bank: usize, band: usize) -> ParameterId {
    address(bank, band, NodeParameter::Enabled)
}
pub const fn kind(bank: usize, band: usize) -> ParameterId {
    address(bank, band, NodeParameter::Kind)
}
pub const fn frequency(bank: usize, band: usize) -> ParameterId {
    address(bank, band, NodeParameter::Frequency)
}
pub const fn gain(bank: usize, band: usize) -> ParameterId {
    address(bank, band, NodeParameter::Gain)
}
pub const fn q(bank: usize, band: usize) -> ParameterId {
    address(bank, band, NodeParameter::Q)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_match_the_nodes_of_the_banded_state() {
        let state = EqState::decode(&banded_state()).unwrap();
        for (index, node) in state.nodes.iter().enumerate() {
            let (bank, band) = (index / BAND_COUNT, index % BAND_COUNT);
            assert_eq!(usize::from(node.bank), bank);
            for (id, field) in [
                (enabled(bank, band), NodeParameter::Enabled),
                (kind(bank, band), NodeParameter::Kind),
                (frequency(bank, band), NodeParameter::Frequency),
                (gain(bank, band), NodeParameter::Gain),
                (q(bank, band), NodeParameter::Q),
            ] {
                assert_eq!(node.id.parameter(field).unwrap(), id);
            }
        }
    }
}
