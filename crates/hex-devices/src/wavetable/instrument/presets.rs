//! Original starting sounds. The menu and the worker use the same ordered list.
//! Settings are applied on control through the ordinary validated parameter API.
use super::{WAVETABLE_DEFINITION, state::*};
use hex_lattice_contract::{
    DeviceContractError, NativeDeviceMetadata, NativeDeviceState, ParameterId,
    ParameterValue::{self, Choice as C, Float as F},
};

type Patch = (&'static str, &'static [(ParameterId, ParameterValue)]);

const PATCHES: &[Patch] = &[
    (
        "bass · undertow",
        &[
            (GAIN, F(0.54)),
            (A_BANK, C(1)),
            (TABLE_POSITION, F(0.68)),
            (SUB_LEVEL, F(0.42)),
            (F1_MODE, C(1)),
            (F1_CUTOFF, F(225.)),
            (F1_DRIVE, F(0.29)),
            (F1_RES, F(0.24)),
            (FILTER_DEPTH, F(0.42)),
            (E3_ATTACK, F(0.001)),
            (E3_DECAY, F(0.19)),
            (VOICE_MODE, C(1)),
            (GLIDE, F(0.065)),
            (RELEASE, F(0.085)),
        ],
    ),
    (
        "keys · porcelain",
        &[
            (GAIN, F(0.32)),
            (A_BANK, C(3)),
            (TABLE_POSITION, F(0.24)),
            (A_PAN, F(-0.15)),
            (B_BANK, C(5)),
            (B_COARSE, F(12.)),
            (B_FINE, F(5.)),
            (B_LEVEL, F(0.24)),
            (B_PAN, F(0.36)),
            (DECAY, F(0.68)),
            (SUSTAIN, F(0.18)),
            (RELEASE, F(0.54)),
            (SCAN_DEPTH, F(0.58)),
            (E2_ATTACK, F(0.001)),
            (E2_DECAY, F(0.13)),
            (F1_MODE, C(1)),
            (F1_CUTOFF, F(4800.)),
        ],
    ),
    (
        "lead · filament",
        &[
            (GAIN, F(0.45)),
            (A_BANK, C(2)),
            (TABLE_POSITION, F(0.55)),
            (A_WARP, C(4)),
            (A_AMOUNT, F(0.29)),
            (UNISON, C(1)),
            (STACK_COUNT, C(1)),
            (DETUNE, F(0.31)),
            (VOICE_MODE, C(1)),
            (GLIDE, F(0.095)),
            (LFOS[0][1], F(5.4)),
            (LFOS[0][4], F(0.25)),
            (ROUTES[0][0], C(4)),
            (ROUTES[0][1], C(4)),
            (ROUTES[0][2], F(0.012)),
            (RELEASE, F(0.18)),
        ],
    ),
    (
        "pad · drift glass",
        &[
            (GAIN, F(0.46)),
            (A_BANK, C(4)),
            (TABLE_POSITION, F(0.46)),
            (B_BANK, C(1)),
            (B_POSITION, F(0.61)),
            (B_LEVEL, F(0.51)),
            (B_FINE, F(-7.)),
            (A_PAN, F(-0.32)),
            (B_PAN, F(0.42)),
            (ATTACK, F(0.46)),
            (RELEASE, F(2.4)),
            (UNISON, C(2)),
            (STACK_COUNT, C(2)),
            (DETUNE, F(0.18)),
            (F1_MODE, C(1)),
            (F1_CUTOFF, F(2100.)),
            (LFOS[0][1], F(0.15)),
            (ROUTES[0][0], C(4)),
            (ROUTES[0][1], C(1)),
            (ROUTES[0][2], F(0.37)),
        ],
    ),
    (
        "texture · relay",
        &[
            (GAIN, F(0.47)),
            (A_BANK, C(7)),
            (TABLE_POSITION, F(0.52)),
            (A_WARP, C(1)),
            (A_AMOUNT, F(0.12)),
            (B_BANK, C(6)),
            (B_COARSE, F(7.)),
            (B_LEVEL, F(0.36)),
            (B_POSITION, F(0.38)),
            (F1_MODE, C(2)),
            (F1_CUTOFF, F(155.)),
            (F2_MODE, C(1)),
            (F2_CUTOFF, F(6100.)),
            (LFOS[0][0], C(5)),
            (LFOS[0][2], C(3)),
            (ROUTES[0][0], C(4)),
            (ROUTES[0][1], C(1)),
            (ROUTES[0][2], F(0.44)),
            (LFOS[1][2], C(5)),
            (ROUTES[1][0], C(5)),
            (ROUTES[1][1], C(6)),
            (ROUTES[1][2], F(0.5)),
            (RELEASE, F(0.35)),
        ],
    ),
    ("init · basic shapes", &[]),
];

pub fn preset_names() -> impl ExactSizeIterator<Item = &'static str> {
    PATCHES.iter().map(|(name, _)| *name)
}

/// Start from factory settings, retaining host trims and any borrowed WAV.
/// A legacy table can also switch back to raw mode with its original geometry.
pub fn preset_for(
    target: &NativeDeviceState,
    index: usize,
) -> Result<NativeDeviceState, DeviceContractError> {
    let (_, settings) = PATCHES.get(index).ok_or(DeviceContractError::InvalidId)?;
    let previous = WavetableState::from_native(target)?;
    let mut patch = WavetableState {
        source: WavetableSource::BasicShapes,
        ..WavetableState::empty()
    };
    if let Some(slot) = previous.source.slot() {
        patch.source = WavetableSource::Sample(slot);
        patch.frame_size = previous.frame_size;
    }
    let initial = patch.to_native()?.with_host_metadata_from(target)?;
    settings.iter().try_fold(initial, |state, &(id, value)| {
        WAVETABLE_DEFINITION.patch_parameter(&state, id, value)
    })
}
