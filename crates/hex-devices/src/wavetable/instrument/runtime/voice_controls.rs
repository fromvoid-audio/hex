//! Note-local oscillator controls. Keep the table bank, interpolation mode,
//! envelope and modulation matrix in the shared prepared patch.
use super::super::state::{
    A_AMOUNT, A_COARSE, A_FINE, A_LEVEL, A_PAN, B_AMOUNT, B_COARSE, B_FINE, B_LEVEL, B_PAN,
    B_POSITION, SUB_LEVEL,
};
use super::*;
use hex_lattice_contract::ParameterId;

fn target(id: ParameterId) -> Option<usize> {
    match id {
        TABLE_POSITION => Some(0),
        GAIN => Some(1),
        A_LEVEL | A_PAN | A_COARSE | A_FINE | B_POSITION | B_LEVEL | B_PAN | B_COARSE | B_FINE
        | SUB_LEVEL | A_AMOUNT | B_AMOUNT => super::super::definition::mix_index(id).map(|i| i + 5),
        _ => None,
    }
}

/// Controls applied to the individual voice before the internal matrix.
pub fn supports_voice_modulation(id: ParameterId) -> bool {
    target(id).is_some()
}

#[derive(Clone, Copy)]
pub(super) struct VoiceLanes<'a> {
    values: &'a dyn NativeParameterAutomation,
    mask: u32,
}

impl<'a> VoiceLanes<'a> {
    pub(super) fn new(values: &'a dyn NativeParameterAutomation) -> Option<Self> {
        if !values.has_voice_modulation() {
            return None;
        }
        let mask = values
            .parameter_ids()
            .iter()
            .filter_map(|&id| target(id))
            .fold(0, |mask, index| mask | (1 << index));
        (mask != 0).then_some(Self { values, mask })
    }
}

#[derive(Clone, Copy)]
pub(super) struct VoiceControls<'a> {
    pub(super) lanes: VoiceLanes<'a>,
    pub(super) start: usize,
    pub(super) tempos: &'a [Option<u32>],
}

#[derive(Clone, Copy)]
pub(super) struct VoiceMix {
    pub(super) position: f64,
    pub(super) gain: f64,
    oscillators: [f32; 16],
}

impl VoiceMix {
    // All four continuous controls for each oscillator and the two warp
    // depths live in the first sixteen contiguous mixer settings.
    pub(super) fn setting(&self, id: ParameterId) -> f32 {
        self.oscillators[(id.value() - A_LEVEL.value()) as usize]
    }

    pub(super) fn new(p: &PreparedWavetableInstrumentRuntime) -> Self {
        Self {
            position: p.table_position,
            gain: p.master_gain,
            oscillators: std::array::from_fn(|i| p.mix.0[i]),
        }
    }

    pub(super) fn at(
        mut self,
        controls: VoiceControls<'_>,
        voice: &mut ActiveVoice,
        offset: usize,
    ) -> Self {
        let position = hex_lattice::ModulationVoice {
            occurrence_id: voice.occurrence_id,
            age_frames: voice.age,
            clock: voice.modulation_clock,
        };
        let mut mask = controls.lanes.mask;
        while mask != 0 {
            let index = mask.trailing_zeros() as usize;
            mask &= mask - 1;
            let descriptor = DESCRIPTORS[index];
            if let Some(value @ ParameterValue::Float(raw)) = controls.lanes.values.voice_value_at(
                descriptor.id,
                controls.start + offset,
                position,
            ) && descriptor.validate(value).is_ok()
            {
                match index {
                    0 => self.position = f64::from(raw),
                    1 => self.gain = f64::from(raw),
                    _ => self.oscillators[index - 5] = raw,
                }
            }
        }
        voice.modulation_clock.advance(controls.tempos[offset]);
        self
    }
}
