//! Specialize the two layers once per note, before the existing stack
//! and modulation matrix. Envelope timing and master controls stay shared.
use super::{
    Model,
    device::{CONTROLS, Settings},
    voices::Layer,
};
use hex_lattice::{ModulationVoice, NativeParameterAutomation};
use hex_lattice_contract::{ParameterId, ParameterValue};

/// The two oscillator rows have the same thirteen controls. Each filter has
/// three continuous values immediately after its power and type switches.
pub fn supports_voice_modulation(id: ParameterId) -> bool {
    matches!(id.value(), 2..=5 | 8..=10 | 15..=18 | 21..=23 | 116..=118 | 122..=124)
}

#[derive(Clone, Copy)]
pub(super) struct VoiceLanes<'a> {
    values: &'a dyn NativeParameterAutomation,
    mask: u128,
}

impl<'a> VoiceLanes<'a> {
    pub(super) fn new(values: &'a dyn NativeParameterAutomation) -> Option<Self> {
        if !values.has_voice_modulation() {
            return None;
        }
        let mask = values
            .parameter_ids()
            .iter()
            .filter(|&&id| supports_voice_modulation(id))
            .fold(0u128, |mask, id| mask | (1 << (id.value() - 1)));
        (mask != 0).then_some(Self { values, mask })
    }
}

#[derive(Clone, Copy)]
pub(super) struct VoiceFrame<'a> {
    pub(super) lanes: VoiceLanes<'a>,
    pub(super) settings: &'a Settings,
    pub(super) offset: usize,
    pub(super) tempo: Option<u32>,
    pub(super) bend: f64,
}

impl VoiceFrame<'_> {
    pub(super) fn apply(self, voice: ModulationVoice, layers: &mut [Layer; 2]) {
        let mut mask = self.lanes.mask;
        while mask != 0 {
            let index = mask.trailing_zeros() as usize;
            mask &= mask - 1;
            let descriptor = CONTROLS[index];
            let Some(value @ ParameterValue::Float(raw)) =
                self.lanes
                    .values
                    .voice_value_at(descriptor.id, self.offset, voice)
            else {
                continue;
            };
            if descriptor.validate(value).is_err() {
                continue;
            }
            let raw = f64::from(raw);
            if index >= 115 {
                let filter = &mut layers[(index - 115) / 6].filter;
                match (index - 115) % 6 {
                    0 => filter.hz = raw,
                    1 => filter.a = raw,
                    _ => filter.b = raw,
                }
                continue;
            }
            let row = index / 13;
            let layer = &mut layers[row];
            match index % 13 {
                1 => layer.shape = raw,
                2 => match &mut layer.model {
                    Model::Shape { width } => *width = raw,
                    Model::Dual { detune } => *detune = raw,
                    Model::Macro { amount, .. } => *amount = raw,
                },
                3 => layer.transpose = raw.round() as i16,
                4 => layer.cents = raw + self.bend,
                // The power switch at the end of each row also gates a modulated level.
                7 if self.settings.0[row * 13 + 12] == ParameterValue::Choice(1) => {
                    layer.level = raw
                }
                8 => layer.pan = raw,
                9 => layer.tone = raw,
                _ => {}
            }
        }
    }
}
