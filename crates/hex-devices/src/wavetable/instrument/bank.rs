//! Immutable octave bands built once on control. Phase steps are measured
//! in turns per sample, so the same bands serve every output rate.

use crate::wavetable::{DEFAULT_WAVETABLE_FRAME_SIZE, WavetableError, basic_shapes};
use hex_lattice::DeviceResourcePcm;
use std::sync::OnceLock;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Bank(&'static [Vec<f32>]);

impl Bank {
    pub(super) fn prepare() -> Result<Self, WavetableError> {
        static BANK: OnceLock<Result<Vec<Vec<f32>>, WavetableError>> = OnceLock::new();
        BANK.get_or_init(|| {
            // One, two, four ... 127 harmonics. Use the largest
            // representable frequency below each exclusive octave edge.
            (1..=8)
                .map(|octave| {
                    basic_shapes(48000, (48000.0_f64 / f64::from(1 << octave)).next_down())
                })
                .collect()
        })
        .as_ref()
        .map(|bands| Self(bands))
        .map_err(|e| *e)
    }

    pub(super) fn pcm(self, step: u64) -> DeviceResourcePcm<'static> {
        let index = step.leading_zeros().saturating_sub(1).min(7) as usize;
        DeviceResourcePcm::Mono(&self.0[index])
    }
}

#[derive(Clone, Copy)]
pub(super) enum Tables<'a> {
    Factory(Bank),
    Imported(DeviceResourcePcm<'a>, usize, usize),
}
impl<'a> Tables<'a> {
    pub(super) fn geometry(self) -> (usize, usize) {
        match self {
            Self::Factory(_) => (usize::from(DEFAULT_WAVETABLE_FRAME_SIZE), 4),
            Self::Imported(_, size, count) => (size, count),
        }
    }
    pub(super) fn pcm(self, step: u64) -> DeviceResourcePcm<'a> {
        match self {
            Self::Factory(bank) => bank.pcm(step),
            Self::Imported(pcm, ..) => pcm,
        }
    }
}
