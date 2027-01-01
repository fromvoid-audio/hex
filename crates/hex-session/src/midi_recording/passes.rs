//! A looping Console overdub is delivered on one continuous clock. Only
//! nonempty passes become edits. Re-project the beat edge on every pass,
//! including the first pickup, so frame rounding never accumulates.
use super::*;
use hex_project::CapturedNoteBatch;

const RANGE: &str = "console overdub exceeds the performance clock";

pub struct MidiOverdub<'a> {
    binding: &'a MidiTakeBinding,
    clip: ClipId,
    scene: SceneId,
    width: u64,
    count: usize,
    end: u64,
}

impl MidiTakeBinding {
    /// Resolve a bounded capture from the first armed pass. Linear clips,
    /// Replace, new slots and Arrangement captures retain their finite rules.
    pub fn overdub(&self, count: usize) -> Result<Option<MidiOverdub<'_>>, &'static str> {
        let MidiTakeTarget::ExistingSession {
            clip,
            scene,
            looping: true,
            overdub: true,
            loop_start,
            loop_end,
            pass_end_perf_beat,
            clock_anchor,
            ..
        } = &self.target
        else {
            return Ok(None);
        };
        if !(1..=MAX_MIDI_TAKE_NOTES).contains(&count) {
            return Err("invalid midi overdub pass count");
        }
        let width = loop_end
            .raw()
            .checked_sub(loop_start.raw())
            .filter(|n| *n > 0)
            .ok_or(RANGE)?;
        let last = width
            .checked_mul((count - 1) as u64)
            .and_then(|duration| pass_end_perf_beat.raw().checked_add(duration))
            .ok_or(RANGE)?;
        let end = anchored_beat_to_frame(&self.tempo, *clock_anchor, BeatTime::from_raw(last))?;
        Ok(Some(MidiOverdub {
            binding: self,
            clip: *clip,
            scene: *scene,
            width,
            count,
            end,
        }))
    }
}

impl MidiOverdub<'_> {
    pub fn clip(&self) -> ClipId {
        self.clip
    }

    pub fn scene(&self) -> SceneId {
        self.scene
    }

    /// Exclusive audible end in the original performance clock.
    pub fn end_frame(&self) -> u64 {
        self.end
    }

    /// Build layers without changing the source or consuming the original
    /// take. A gate crossing the seam belongs to its attack pass and closes
    /// at that pass's end. It never becomes a second attack at loop start.
    pub fn layers(
        &self,
        project: &Project,
        notes: &[RecordedMidiNote],
        expressions: &[RecordedNoteExpression],
        stop_frame: u64,
    ) -> Result<Vec<CapturedNoteBatch>, &'static str> {
        self.binding.validate(project)?;
        if stop_frame > self.end {
            return Err("midi overdub exceeded the admitted passes");
        }
        finish::validate_notes(
            notes,
            expressions,
            self.binding.first_frame,
            self.end,
            stop_frame,
        )?;
        let mut layers = Vec::new();
        layers
            .try_reserve_exact(notes.len().min(self.count))
            .map_err(|_| "could not reserve midi overdub passes")?;
        let mut pass = self.binding.clone();
        let mut start = 0;
        for index in 0..self.count {
            if start == notes.len() {
                break;
            }
            if index != 0 {
                let MidiTakeTarget::ExistingSession {
                    anchor_perf_beat,
                    pass_end_perf_beat,
                    anchor_source_beat,
                    loop_start,
                    clock_anchor,
                    ..
                } = &mut pass.target
                else {
                    return Err("overdub lost the console clip");
                };
                *anchor_perf_beat = *pass_end_perf_beat;
                *anchor_source_beat = *loop_start;
                *pass_end_perf_beat = BeatTime::from_raw(
                    anchor_perf_beat
                        .raw()
                        .checked_add(self.width)
                        .ok_or(RANGE)?,
                );
                pass.first_frame = pass.end_frame;
                pass.end_frame =
                    anchored_beat_to_frame(&pass.tempo, *clock_anchor, *pass_end_perf_beat)?;
                if pass.end_frame <= pass.first_frame {
                    return Err(RANGE);
                }
            }
            let end =
                start + notes[start..].partition_point(|note| note.start_frame < pass.end_frame);
            if start < end {
                let curves = if expressions.is_empty() {
                    &[]
                } else {
                    &expressions[start..end]
                };
                layers.push(finish::session_notes(&pass, &notes[start..end], curves)?);
                start = end;
            }
        }
        if start != notes.len() {
            return Err(RANGE);
        }
        Ok(layers)
    }
}
