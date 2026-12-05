//! Rendered MIDI span intervals, copied analytic release voices, and power-off fades.
use super::*;

/// One immutable rendered-note interval in absolute project frames.
#[derive(Clone, Copy, Debug)]
pub struct MidiRenderSpan {
    /// Direction-aware source-window clipping provenance, not a new note-on.
    pub starts_inside_gate: bool,
    pub start_frame: u64,
    pub gate_end_frame: u64,
    pub end_frame: u64,
    /// Absolute Q32.32 onset and gate boundary used to remap revisions.
    pub onset_beat: BeatTime,
    pub gate_end_beat: BeatTime,
    pub pitch: u8,
    pub channel: u8,
    pub velocity: u8,
    pub expression: hex_project::NoteExpression,
    pub track: hex_project::TrackId,
    pub clip: hex_project::ClipId,
    pub note: hex_project::NoteId,
    pub iteration: u64,
    pub(crate) sampler_index: Option<u16>,
}

impl MidiRenderSpan {
    #[inline]
    pub(crate) fn has_voice(&self) -> bool {
        self.sampler_index.is_some()
    }
}

/// Opaque copied analytic voice retained after a route is replaced.
#[derive(Clone, Copy, Debug)]
pub struct MidiReleaseVoice {
    start_frame: u64,
    gate_end_frame: u64,
    end_frame: u64,
    voice: crate::midi_note_bank::PreparedMidiNote,
    power_fade: Option<AnalyticPowerFade>,
}

/// The host fade has its own deadline so loop clipping cannot change its slope.
#[derive(Clone, Copy, Debug)]
struct AnalyticPowerFade {
    end_frame: u64,
    frames: NonZeroU32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReleaseVoiceError {
    ArithmeticOverflow,
}

impl MidiRenderSpan {
    pub(crate) fn release_at(
        self,
        cut_frame: u64,
        template: &PreparedMidiInstrumentTemplate,
    ) -> Result<Option<MidiReleaseVoice>, ReleaseVoiceError> {
        if cut_frame < self.start_frame || cut_frame >= self.end_frame {
            return Ok(None);
        }
        let Some(voice) = template.span_voice(&self) else {
            return Ok(None);
        };
        if cut_frame < self.gate_end_frame {
            let end_frame = cut_frame
                .checked_add(voice.release_frames())
                .ok_or(ReleaseVoiceError::ArithmeticOverflow)?;
            Ok(Some(MidiReleaseVoice {
                start_frame: self.start_frame,
                gate_end_frame: cut_frame,
                end_frame,
                voice,
                power_fade: None,
            }))
        } else {
            Ok(Some(MidiReleaseVoice {
                start_frame: self.start_frame,
                gate_end_frame: self.gate_end_frame,
                end_frame: self.end_frame,
                voice,
                power_fade: None,
            }))
        }
    }

    pub(crate) fn reconcile_at(
        self,
        cut_frame: u64,
        remapped_gate_end: Option<u64>,
        template: &PreparedMidiInstrumentTemplate,
    ) -> Result<Option<MidiReleaseVoice>, ReleaseVoiceError> {
        if cut_frame < self.start_frame || cut_frame >= self.end_frame {
            return Ok(None);
        }
        if cut_frame >= self.gate_end_frame {
            return self.release_at(cut_frame, template);
        }
        let Some(gate_end_frame) = remapped_gate_end.filter(|frame| *frame > cut_frame) else {
            return self.release_at(cut_frame, template);
        };
        let Some(voice) = template.span_voice(&self) else {
            return Ok(None);
        };
        let end_frame = gate_end_frame
            .checked_add(voice.release_frames())
            .ok_or(ReleaseVoiceError::ArithmeticOverflow)?;
        Ok(Some(MidiReleaseVoice {
            start_frame: self.start_frame,
            gate_end_frame,
            end_frame,
            voice,
            power_fade: None,
        }))
    }
}

impl MidiReleaseVoice {
    pub(crate) fn start_frame(&self) -> u64 {
        self.start_frame
    }

    pub(crate) fn context_ref(&self) -> Option<crate::midi_note_bank::SharedContextRef> {
        self.voice.context_ref()
    }

    pub(crate) fn set_context_ref(&mut self, context: crate::midi_note_bank::SharedContextRef) {
        self.voice = self.voice.with_context_ref(context);
    }

    pub(crate) fn sampler(&self) -> PreparedMidiNote {
        self.voice
    }

    pub(crate) fn set_sampler(&mut self, sampler: PreparedMidiNote) {
        self.voice = sampler;
    }

    pub(crate) fn detach(
        &mut self,
        transitions: &[Option<hex_lattice::analytic::AnalyticContinuation>],
    ) {
        self.voice = self.voice.detach(transitions);
    }

    pub(crate) fn sample_at_with_continuation(
        &self,
        frame: u64,
        contexts: &crate::shared_analytic::SharedAnalyticContextTable,
        retained: &[Option<std::sync::Arc<crate::shared_analytic::SharedContextOwner>>],
        transitions: &[Option<hex_lattice::analytic::AnalyticContinuation>],
    ) -> Result<Option<[f32; 2]>, crate::Invalid> {
        self.sample_at_with_clock(frame, frame, contexts, retained, transitions)
    }

    /// Source age may advance while transport is paused. The parameter clock
    /// remains musical time so a held revision ramp freezes until Play resumes.
    pub(crate) fn sample_at_with_clock(
        &self,
        frame: u64,
        parameter_frame: u64,
        contexts: &crate::shared_analytic::SharedAnalyticContextTable,
        retained: &[Option<std::sync::Arc<crate::shared_analytic::SharedContextOwner>>],
        transitions: &[Option<hex_lattice::analytic::AnalyticContinuation>],
    ) -> Result<Option<[f32; 2]>, crate::Invalid> {
        if frame < self.start_frame || frame >= self.end_frame {
            return Ok(None);
        }
        self.voice
            .sample_at(
                contexts,
                retained,
                transitions,
                parameter_frame,
                frame - self.start_frame,
                self.gate_end_frame - self.start_frame,
            )
            .map(|sample| Some(self.apply_power_fade(frame, sample)))
    }

    fn apply_power_fade(&self, frame: u64, sample: [f32; 2]) -> [f32; 2] {
        let Some(fade) = self.power_fade else {
            return sample;
        };
        let remaining = fade
            .end_frame
            .saturating_sub(frame)
            .min(u64::from(fade.frames.get()));
        let gain = remaining as f32 / fade.frames.get() as f32;
        sample.map(|channel| channel * gain)
    }

    /// Fade the already audible voice on the source clock without extending its
    /// natural release or restarting an in-progress Power Off fade.
    pub(crate) fn power_off_at(&mut self, frame: u64, sample_rate: u32) {
        if self.power_fade.is_some() {
            return;
        }
        let limit = sample_rate.div_ceil(200).max(1);
        let remaining = self.end_frame.saturating_sub(frame).min(u64::from(limit));
        let Some(frames) = NonZeroU32::new(remaining as u32) else {
            return;
        };
        self.end_frame = frame + u64::from(frames.get());
        self.power_fade = Some(AnalyticPowerFade {
            end_frame: self.end_frame,
            frames,
        });
    }

    pub(crate) fn end_frame(&self) -> u64 {
        self.end_frame
    }

    pub(crate) fn gate_end_frame(&self) -> u64 {
        self.gate_end_frame
    }

    pub(crate) fn reconcile_at(
        self,
        cut_frame: u64,
        remapped_gate_end: Option<u64>,
    ) -> Result<Option<Self>, ReleaseVoiceError> {
        if cut_frame >= self.end_frame {
            return Ok(None);
        }
        if self.power_fade.is_some() || cut_frame >= self.gate_end_frame {
            return Ok(Some(self));
        }
        let Some(gate_end_frame) = remapped_gate_end.filter(|frame| *frame > cut_frame) else {
            return Ok(Some(Self {
                start_frame: self.start_frame,
                gate_end_frame: cut_frame,
                end_frame: cut_frame
                    .checked_add(self.voice.release_frames())
                    .ok_or(ReleaseVoiceError::ArithmeticOverflow)?,
                ..self
            }));
        };
        let end_frame = gate_end_frame
            .checked_add(self.voice.release_frames())
            .ok_or(ReleaseVoiceError::ArithmeticOverflow)?;
        Ok(Some(Self {
            start_frame: self.start_frame,
            gate_end_frame,
            end_frame,
            ..self
        }))
    }

    /// End this voice no later than performance `frame`, a loop wrap.
    /// Unedited looped playback stops an occurrence at the wrap, so a voice
    /// released before it must not sound over the next pass.
    pub(crate) fn ending_by(self, frame: u64) -> Self {
        Self {
            gate_end_frame: self.gate_end_frame.min(frame),
            end_frame: self.end_frame.min(frame),
            ..self
        }
    }

    pub(crate) fn from_finite_span(
        start_frame: u64,
        gate_end_frame: u64,
        end_frame: u64,
        voice: PreparedMidiNote,
        source_cut: u64,
        performance_cut: u64,
    ) -> Result<Option<Self>, ReleaseVoiceError> {
        if source_cut < start_frame || source_cut >= end_frame {
            return Ok(None);
        }
        let released = if source_cut < gate_end_frame {
            Self {
                start_frame,
                gate_end_frame: source_cut,
                end_frame: source_cut
                    .checked_add(voice.release_frames())
                    .ok_or(ReleaseVoiceError::ArithmeticOverflow)?,
                voice,
                power_fade: None,
            }
        } else {
            Self {
                start_frame,
                gate_end_frame,
                end_frame,
                voice,
                power_fade: None,
            }
        };
        released.rebase(source_cut, performance_cut).map(Some)
    }

    pub(crate) fn from_finite_span_preserving_gate(
        start_frame: u64,
        gate_end_frame: u64,
        end_frame: u64,
        voice: PreparedMidiNote,
        source_cut: u64,
        performance_cut: u64,
    ) -> Result<Option<Self>, ReleaseVoiceError> {
        if source_cut < start_frame || source_cut >= end_frame {
            return Ok(None);
        }
        Self {
            start_frame,
            gate_end_frame,
            end_frame,
            voice,
            power_fade: None,
        }
        .rebase(source_cut, performance_cut)
        .map(Some)
    }

    fn rebase(self, source_cut: u64, performance_cut: u64) -> Result<Self, ReleaseVoiceError> {
        let elapsed = source_cut
            .checked_sub(self.start_frame)
            .ok_or(ReleaseVoiceError::ArithmeticOverflow)?;
        let start_frame = performance_cut
            .checked_sub(elapsed)
            .ok_or(ReleaseVoiceError::ArithmeticOverflow)?;
        let gate_elapsed = source_cut.saturating_sub(self.gate_end_frame);
        let gate_end_frame = if self.gate_end_frame > source_cut {
            performance_cut
                .checked_add(self.gate_end_frame - source_cut)
                .ok_or(ReleaseVoiceError::ArithmeticOverflow)?
        } else {
            performance_cut
                .checked_sub(gate_elapsed)
                .ok_or(ReleaseVoiceError::ArithmeticOverflow)?
        };
        let end_elapsed = self
            .end_frame
            .checked_sub(source_cut)
            .ok_or(ReleaseVoiceError::ArithmeticOverflow)?;
        let end_frame = performance_cut
            .checked_add(end_elapsed)
            .ok_or(ReleaseVoiceError::ArithmeticOverflow)?;
        Ok(Self {
            start_frame,
            gate_end_frame,
            end_frame,
            ..self
        })
    }

    #[cfg(test)]
    pub(crate) fn sample_at(
        &self,
        frame: u64,
        contexts: &crate::shared_analytic::SharedAnalyticContextTable,
        retained: &[Option<std::sync::Arc<crate::shared_analytic::SharedContextOwner>>],
    ) -> Option<[f32; 2]> {
        if frame < self.start_frame || frame >= self.end_frame {
            return None;
        }
        self.voice
            .sample(
                contexts,
                retained,
                frame - self.start_frame,
                self.gate_end_frame - self.start_frame,
            )
            .map(|sample| self.apply_power_fade(frame, sample))
    }
}

#[cfg(test)]
mod note_bank_lifetime_tests {
    use super::*;
    use crate::midi_note_bank::PreparedMidiNoteBank;
    use std::sync::{Arc, Weak};

    struct TestInstrument;

    impl PreparedNativeInstrument for TestInstrument {
        fn prepare_note(
            &self,
            _pitch: u8,
            _velocity: u8,
        ) -> Result<PreparedAnalyticNote, hex_lattice_contract::DeviceContractError> {
            let mut payload = [0; hex_lattice::ANALYTIC_NOTE_PAYLOAD_WORDS];
            payload[hex_lattice::ANALYTIC_NOTE_PAYLOAD_WORDS - 1] = u64::from(0.25_f32.to_bits());
            Ok(PreparedAnalyticNote::new(payload, 4, test_sample))
        }
    }

    fn test_sample(
        payload: &[u64; hex_lattice::ANALYTIC_NOTE_PAYLOAD_WORDS],
        age: u64,
        gate: u64,
        release: u64,
        _resources: &dyn hex_lattice::DeviceResources,
    ) -> [f32; 2] {
        if age < gate.saturating_add(release) {
            [
                f32::from_bits(payload[hex_lattice::ANALYTIC_NOTE_PAYLOAD_WORDS - 1] as u32),
                -0.5,
            ]
        } else {
            [0.0; 2]
        }
    }

    #[test]
    fn copied_release_voice_does_not_retain_its_note_bank() {
        let mut keys = PreparedMidiNoteBank::empty_keys();
        PreparedMidiNoteBank::add_key(&mut keys, 60, 100).unwrap();
        let bank = PreparedMidiNoteBank::prepare(&mut keys, &TestInstrument, None, None).unwrap();
        let sampler = bank.sampler(bank.index(60, 100).unwrap()).unwrap();
        let weak: Weak<PreparedMidiNoteBank> = Arc::downgrade(&bank);
        let release = MidiReleaseVoice::from_finite_span(0, 2, 6, sampler, 2, 2)
            .unwrap()
            .unwrap();
        drop(bank);
        assert!(weak.upgrade().is_none());
        assert_eq!(
            release.sample_at(
                3,
                &crate::shared_analytic::SharedAnalyticContextTable::default(),
                &[],
            ),
            Some([0.25, -0.5])
        );
    }
}
