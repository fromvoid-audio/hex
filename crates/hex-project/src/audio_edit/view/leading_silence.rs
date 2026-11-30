use super::*;

impl Clip {
    /// Prepare an earlier gate for a finite musical read. The caller owns
    /// Arrangement admission and must only install this projection once its
    /// playback and editor consumers can represent the silent interval.
    pub fn with_musical_leading_silence(
        &self,
        gate_start: u64,
        tempo: &TempoMap,
    ) -> Result<Self, Invalid> {
        let mut result = self.with_musical_leading_silence_source(gate_start, tempo)?;
        retain_outer_fade_crop_context(self, &mut result, tempo)?;
        Ok(result)
    }

    // A retained trim can rewind the source first. Its outer caller carries the
    // one context transfer from the original clip across both steps.
    pub(in super::super) fn with_musical_leading_silence_source(
        &self,
        gate_start: u64,
        tempo: &TempoMap,
    ) -> Result<Self, Invalid> {
        let edit = self
            .audio_edit()
            .filter(|edit| {
                matches!(edit.domain.clock, AudioDomainClock::Beats(_))
                    && edit.content_view.is_none()
                    && edit
                        .placement
                        .is_none_or(|p| p.mode != AudioViewMode::Repeat)
            })
            .ok_or(Invalid("leading silence needs a finite musical one-shot"))?;
        if gate_start >= self.start {
            return Err(Invalid("leading gate must precede its current start"));
        }
        let old = AudioViewProjection::new(self, tempo)?.occurrence(0)?;
        let processing = edit.processing_tempo(tempo);
        let reference = edit.reference_for_processing_origin(edit.processing_origin()?)?;
        let first = audio_projection_frame(processing, reference)?;
        let displacement = i128::from(self.start) - first;
        let new_reference =
            audio_projection_beat(processing, i128::from(gate_start) - displacement)?;
        let extension = u64::try_from(reference - new_reference)
            .ok()
            .filter(|extension| *extension != 0)
            .ok_or(Invalid("leading gate has no musical extent"))?;
        let placement = edit.placement.unwrap_or(AudioViewPlacement {
            mode: AudioViewMode::Once,
            outer_length: AudioDomainClock::Beats(BeatTime::from_raw(
                edit.view_end - edit.view_start,
            )),
            cycle_phase: 0,
        });
        let leading = placement
            .mode
            .leading_ticks()
            .checked_add(extension)
            .ok_or(Invalid("leading gate exceeds musical range"))?;
        let length = placement
            .outer_length
            .length()
            .checked_add(extension)
            .ok_or(Invalid("leading gate exceeds musical range"))?;

        let mut result = self.clone();
        let mut edit = edit.clone();
        if edit.processing_projection.is_some() {
            let gate = tempo.frame_to_beat(gate_start)?;
            edit.set_reference_start_raw(Some(i128::from(gate.raw())))?;
            edit.placement_start_offset =
                i8::try_from(i128::from(gate_start) - i128::from(tempo.beat_to_frame(gate)?))
                    .ok()
                    .filter(|offset| (-1..=1).contains(offset))
                    .ok_or(Invalid("leading gate exceeds its frame residual"))?;
            edit.placement_end_offset = 0;
        } else {
            edit.set_reference_start_raw(Some(new_reference))?;
        }
        edit.placement = Some(AudioViewPlacement {
            mode: AudioViewMode::OnceWithLead(leading),
            outer_length: AudioDomainClock::Beats(BeatTime::from_raw(length)),
            cycle_phase: placement.cycle_phase,
        });
        result.start = gate_start;
        result.duration = self
            .start
            .checked_add(self.duration)
            .and_then(|end| end.checked_sub(gate_start))
            .ok_or(Invalid("leading gate exceeds Arrangement frames"))?;
        result.fade = ClipFade::neutral(result.duration)?;
        result.edit = Some(Arc::new(edit));
        let new = AudioViewProjection::new(&result, tempo)?.occurrence(0)?;
        if new
            != (AudioViewOccurrence {
                elapsed_start: old
                    .elapsed_start
                    .checked_add(extension)
                    .ok_or(Invalid("leading gate exceeds musical range"))?,
                elapsed_end: old
                    .elapsed_end
                    .checked_add(extension)
                    .ok_or(Invalid("leading gate exceeds musical range"))?,
                ..old
            })
        {
            return Err(Invalid(
                "leading gate would change the retained source read",
            ));
        }
        Ok(result)
    }
}
