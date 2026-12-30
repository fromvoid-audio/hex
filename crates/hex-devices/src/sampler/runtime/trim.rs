//! A changed end normally takes effect at the carried sample cursor. Preserve
//! the read origin of reverse hits and de-click a forward trim that would
//! otherwise cut off an audible hit in a single frame.
use super::*;

#[derive(Clone, Copy)]
pub(super) struct CarriedEnd {
    end: std::num::NonZeroU32,
    fade_out_frames: u32,
}

impl CarriedEnd {
    fn new(end: usize, fade_out_frames: u32) -> Option<Self> {
        // Admitted sample ends are in 1..=MAX_SAMPLE_FRAMES. Keeping the
        // nonzero representation makes the optional override eight bytes.
        Some(Self {
            end: std::num::NonZeroU32::new(end as u32)?,
            fade_out_frames,
        })
    }
}

impl ActiveVoice {
    #[inline]
    pub(super) fn coefficients(
        &self,
        prepared: &PreparedSamplerRuntime,
    ) -> Option<VoiceCoefficients> {
        let mut note = prepared.note_coefficients(self.pitch)?;
        if let Some(trim) = self.carried_end {
            note.region.end = trim.end.get() as usize;
            note.fade_out_frames = trim.fade_out_frames;
            if note.reverse
                && let Some(region) = prepared.base_loop_region
            {
                let start = note.region.end - region.end;
                note.loop_offsets = Some((start, note.region.end - region.start));
                note.loop_crossfade = prepared
                    .requested_loop_crossfade
                    .min(region.end - region.start)
                    .min(start);
            }
        }
        Some(note)
    }

    fn trim_end(
        &mut self,
        previous: &PreparedSamplerRuntime,
        target: &PreparedSamplerRuntime,
        midi: &MidiState,
    ) {
        // A second publication must not restart a fade or move a reverse cursor.
        if self.carried_end.is_some() {
            return;
        }
        let Some(old) = previous.note_coefficients(self.pitch) else {
            return;
        };
        let Some(new) = target.note_coefficients(self.pitch) else {
            return;
        };
        if old.region.end == new.region.end {
            return;
        }
        if old.reverse {
            self.carried_end = CarriedEnd::new(old.region.end, old.fade_out_frames);
            return;
        }
        if new.region.end >= old.region.end || new.loop_offsets.is_some() && !self.loop_released {
            return;
        }
        let step = midi.effective_step(
            new.step,
            self.pitch_offset_cents,
            target.v4.pitch_bend_range,
        );
        let fade = u128::from(step) * u128::from(target.steal_fade_frames());
        let new_limit = (new.region.end - new.region.start) as u128 * ONE;
        if self.position.saturating_add(fade) <= new_limit {
            return;
        }
        // The extra read stays within the old admitted region and lasts at
        // most one de-click ramp, rounded up to a source frame.
        let length = (old.region.end - old.region.start) as u128;
        let end = self.position.saturating_add(fade).div_ceil(ONE).min(length);
        let cursor = self.position / ONE;
        let remaining = length.saturating_sub(cursor);
        if remaining == 0 {
            return;
        }
        // Rescale an existing fade so the ramp starts at its current level.
        let original_fade = u128::from(old.fade_out_frames).min(length);
        let span = ((end - cursor) * original_fade.max(remaining)).div_ceil(remaining);
        self.carried_end = CarriedEnd::new(old.region.start + end as usize, span as u32);
    }
}

impl SamplerRuntime {
    pub(super) fn carry_end_edit(&mut self, previous: &PreparedSamplerRuntime) {
        if self.prepared.base_region.end == previous.base_region.end {
            return;
        }
        for voice in self
            .active
            .iter_mut()
            .flatten()
            .chain(self.fading.iter_mut().flatten().map(|fade| &mut fade.voice))
        {
            voice.trim_end(previous, &self.prepared, &self.midi);
        }
    }
}
