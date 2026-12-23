//! Bridge a live curve replacement in normalized parameter space. Only the
//! difference at the last committed beat decays. A remote edit therefore
//! leaves current playback and authored steps untouched.
use super::*;

impl PartialEq for PreparedParameterAutomationLane {
    fn eq(&self, other: &Self) -> bool {
        self.descriptor == other.descriptor
            && self.mapping == other.mapping
            && self.source == other.source
            && self.touch == other.touch
    }
}

#[derive(Clone, Copy, Default)]
pub(crate) struct EditCursor {
    last_beat: Option<u64>,
    remaining: u32,
    total: u32,
}

impl EditCursor {
    pub(crate) fn advance(&mut self, clock: Option<&dyn NativeInstrumentClock>, frames: usize) {
        let Some(last) = frames.checked_sub(1) else {
            return;
        };
        self.last_beat = clock.and_then(|clock| clock.arrangement_beat_at_offset(last));
        self.remaining = self
            .remaining
            .saturating_sub(u32::try_from(frames).unwrap_or(u32::MAX));
    }
}

impl PreparedParameterAutomation {
    pub(crate) fn inherit_edit(&mut self, old: &Self, cursor: EditCursor, rate: u32) -> EditCursor {
        let Some(beat) = cursor.last_beat else {
            return EditCursor::default();
        };
        // Rebase rapid edits on the value actually delivered, including the
        // unexpired part of an earlier correction. Unrelated publications
        // preserve the remaining duration instead of restarting the ramp.
        let mut next = cursor;
        let mut changed = false;
        for (index, id) in self.ids.iter().enumerate() {
            self.lanes[index].edit_delta = 0.0;
            let Ok(prior) = old.ids.binary_search(id) else {
                continue;
            };
            let lane = &self.lanes[index];
            if !matches!(
                lane.mapping,
                Mapping::Float {
                    increment: None,
                    ..
                }
            ) || lane.mapping != old.lanes[prior].mapping
            {
                continue;
            }
            let before = old.block(None, 0).normalized_at_beat(prior, beat);
            let after = self.block(None, 0).normalized_at_beat(index, beat);
            if let (Some(a), Some(b)) = (before, after) {
                let residual = cursor.residual(old.lanes[prior].edit_delta);
                self.lanes[index].edit_delta = (a + residual).clamp(0.0, 1.0) - b;
                changed |= a != b;
            }
        }
        if changed {
            next.total = hex_dsp::ramp_frames_for_ms(rate, 5.0).unwrap_or(1).max(1);
            next.remaining = next.total;
        } else if cursor.remaining > 0 {
            next.total = cursor.remaining;
        }
        next
    }
}

impl ParameterAutomationBlock<'_> {
    pub(super) fn editing(&self, index: usize) -> bool {
        self.edit.remaining != 0 && self.program.lanes[index].edit_delta != 0.0
    }

    pub(super) fn edited_normalized(&self, index: usize, beat: u64, offset: usize) -> Option<f32> {
        let value = self.normalized_at_beat(index, beat)?;
        if offset >= self.edit.remaining as usize {
            return Some(value);
        }
        let weight = (self.edit.remaining as usize - offset - 1) as f32 / self.edit.total as f32;
        Some((value + self.program.lanes[index].edit_delta * weight).clamp(0.0, 1.0))
    }

    pub(super) fn provider_at(
        &self,
        index: usize,
        beat: u64,
        offset: usize,
    ) -> Option<CanonicalValue> {
        if self.editing(index) && offset < self.edit.remaining as usize {
            self.program.lanes[index]
                .mapping
                .value(self.edited_normalized(index, beat, offset)?)
                .ok()
        } else {
            self.value_at_beat(index, beat)
        }
    }
}

impl EditCursor {
    fn residual(self, delta: f32) -> f32 {
        if self.remaining == 0 {
            0.0
        } else {
            delta * self.remaining as f32 / self.total as f32
        }
    }

    pub(super) fn last_value(
        self,
        program: &PreparedParameterAutomation,
        index: usize,
    ) -> Option<f32> {
        if !matches!(
            program.lanes[index].mapping,
            Mapping::Float {
                increment: None,
                ..
            }
        ) {
            return None;
        }
        program
            .block(None, 0)
            .normalized_at_beat(index, self.last_beat?)
    }

    /// The edit cursor is shared by the device. When restarting it, preserve
    /// the remaining correction on every lane, including rapid reversals.
    pub(super) fn rebase(
        &mut self,
        program: &mut PreparedParameterAutomation,
        index: usize,
        previous: Option<f32>,
        rate: u32,
    ) {
        let (Some(a), Some(b)) = (previous, self.last_value(program, index)) else {
            return;
        };
        if a == b {
            return;
        }
        for lane in &mut program.lanes {
            lane.edit_delta = self.residual(lane.edit_delta);
        }
        let delta = &mut program.lanes[index].edit_delta;
        *delta = (a + *delta).clamp(0.0, 1.0) - b;
        self.total = hex_dsp::ramp_frames_for_ms(rate, 5.0).unwrap_or(1).max(1);
        self.remaining = self.total;
    }
}
