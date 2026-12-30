//! Note-relative time belongs to the provider's existing voice. There is no
//! occurrence registry to clean up when a voice is stolen or retriggered.
use super::*;

/// Musical time accumulated since note-on, independent of transport wraps.
/// Advance once per rendered voice frame. Missing tempos use each source's
/// own prepared fallback for just those frames.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct VoiceModulationClock {
    clocked_frames: u64,
    micro_bpm_sum: f64,
}

impl VoiceModulationClock {
    #[inline]
    pub fn advance(&mut self, tempo_micro_bpm: Option<u32>) {
        if let Some(tempo) = tempo_micro_bpm.filter(|&tempo| tempo != 0) {
            self.clocked_frames = self.clocked_frames.saturating_add(1);
            self.micro_bpm_sum += f64::from(tempo);
        }
    }
}

/// A provider's voice at the start of the requested sample.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ModulationVoice {
    pub occurrence_id: u64,
    pub age_frames: u64,
    pub clock: VoiceModulationClock,
}

impl ModulationVoice {
    fn cycles(self, timing: Timing, sample_rate: f64) -> Result<f64, Error> {
        match timing {
            Timing::Free(rate) => Ok(self.age_frames as f64 * rate.cycles_per_frame()),
            Timing::Tempo {
                beats_per_cycle,
                fallback,
            } => {
                let missing = self
                    .age_frames
                    .checked_sub(self.clock.clocked_frames)
                    .ok_or(Error::InvalidParameterValue)?;
                let beats = self.clock.micro_bpm_sum / (60_000_000. * sample_rate);
                Ok(beats / beats_per_cycle + missing as f64 * fallback.cycles_per_frame())
            }
        }
    }
}

impl PreparedModulationSource {
    /// Opt in after setting a note trigger. The shared output remains the
    /// most recent note for meters. Only local instrument controls may ask
    /// for the separate position of an individual voice.
    pub fn with_per_voice(mut self) -> Result<Self, Error> {
        match &mut self.initial {
            SourceState::Lfo {
                trigger: LfoTrigger::Note | LfoTrigger::RandomNote,
                per_voice,
                ..
            }
            | SourceState::Random {
                trigger: RandomTrigger::Note,
                per_voice,
                ..
            } => *per_voice = true,
            _ => return Err(Error::UnsupportedProcessingClass),
        }
        Ok(self)
    }

    pub fn is_per_voice(&self) -> bool {
        self.initial.is_per_voice()
    }
}

impl SourceState {
    pub(super) fn is_per_voice(&self) -> bool {
        matches!(
            self,
            Self::Lfo {
                per_voice: true,
                ..
            } | Self::Random {
                per_voice: true,
                ..
            }
        )
    }

    pub(super) fn voice_sample(
        &self,
        sample_rate: f64,
        voice: ModulationVoice,
    ) -> Result<Option<f32>, Error> {
        let sample = match self {
            Self::Lfo {
                oscillator,
                timing,
                trigger,
                per_voice: true,
            } => oscillator
                .voice_sample(
                    voice.cycles(*timing, sample_rate)?,
                    voice.age_frames,
                    (*trigger == LfoTrigger::RandomNote).then_some(voice.occurrence_id),
                )
                .map_err(|_| Error::InvalidParameterValue)?,
            Self::Random {
                random,
                timing,
                per_voice: true,
                ..
            } => random
                .voice_sample(voice.cycles(*timing, sample_rate)?, voice.occurrence_id)
                .map_err(|_| Error::InvalidParameterValue)?,
            _ => return Ok(None),
        };
        Ok(Some(sample))
    }
}
