//! Immutable octave bands built once on control. Phase steps are measured
//! in turns per sample, so the same bands serve every output rate.

use crate::wavetable::{BANK_NAMES, DEFAULT_WAVETABLE_FRAME_SIZE, WavetableError, factory_cycles};
use hex_lattice::DeviceResourcePcm;
use std::sync::OnceLock;

type OctaveBands = Vec<Vec<f32>>;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Bank(&'static [OctaveBands]);

impl Bank {
    pub(super) fn prepare() -> Result<Self, WavetableError> {
        static BANK: OnceLock<Result<Vec<OctaveBands>, WavetableError>> = OnceLock::new();
        BANK.get_or_init(|| {
            // One, two, four ... 127 harmonics. Use the largest
            // representable frequency below each exclusive octave edge.
            (0..BANK_NAMES.len())
                .map(|bank| {
                    (1..=8)
                        .map(|octave| {
                            factory_cycles(
                                bank,
                                48000,
                                (48000.0_f64 / f64::from(1 << octave)).next_down(),
                            )
                        })
                        .collect()
                })
                .collect()
        })
        .as_ref()
        .map(|bands| Self(bands))
        .map_err(|e| *e)
    }

    pub(super) fn pcm(self, step: u64, bank_index: usize) -> DeviceResourcePcm<'static> {
        let index = step.leading_zeros().saturating_sub(1).min(7) as usize;
        DeviceResourcePcm::Mono(&self.0[bank_index][index])
    }
}

#[derive(Clone, Copy)]
pub(super) enum Tables<'a> {
    Factory(Bank),
    Imported(DeviceResourcePcm<'a>, usize, usize),
    Sample(DeviceResourcePcm<'a>, usize, usize, Bank),
}
impl<'a> Tables<'a> {
    pub(super) fn input(self, mode: f32) -> Self {
        match self {
            Self::Sample(_, _, _, bank) if mode == 0. => Self::Factory(bank),
            _ => self,
        }
    }

    /// Span the original from the first through the final full window,
    /// including when its length isn't an exact multiple of the cycle size.
    pub(super) fn offset(self, index: usize) -> usize {
        match self {
            Self::Sample(pcm, size, count, _) => index * (pcm.frames() - size) / (count - 1).max(1),
            _ => index * self.geometry().0,
        }
    }
    pub(super) fn geometry(self) -> (usize, usize) {
        match self {
            Self::Factory(_) => (usize::from(DEFAULT_WAVETABLE_FRAME_SIZE), 4),
            Self::Imported(_, size, count) | Self::Sample(_, size, count, _) => (size, count),
        }
    }
    pub(super) fn pcm(self, step: u64, bank_index: usize) -> DeviceResourcePcm<'a> {
        match self {
            Self::Factory(bank) => bank.pcm(step, bank_index),
            Self::Imported(pcm, ..) | Self::Sample(pcm, ..) => pcm,
        }
    }
}
