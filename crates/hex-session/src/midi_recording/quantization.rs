//! Project Arrangement and Console grid positions onto audible performance frames.

use super::*;

impl MidiTakeBinding {
    /// The input grid uses Arrangement beats, source beats for a Console
    /// pass, or performance beats for a new Console clip. Audibility always depends on the actual performance clock.
    pub(super) fn grid_beat(&self, frame: u64) -> Result<BeatTime, &'static str> {
        if let MidiTakeTarget::NewSession { clock_anchor, .. } = &self.target {
            return anchored_frame_to_beat(&self.tempo, *clock_anchor, frame);
        }
        let MidiTakeTarget::ExistingSession {
            clock_anchor,
            anchor_perf_beat,
            pass_end_perf_beat,
            anchor_source_beat,
            pass_source_end,
            ..
        } = &self.target
        else {
            return self.tempo.frame_to_beat(frame).map_err(|e| e.0);
        };
        let perf = anchored_frame_to_beat(&self.tempo, *clock_anchor, frame)?;
        let elapsed = perf
            .raw()
            .clamp(anchor_perf_beat.raw(), pass_end_perf_beat.raw())
            - anchor_perf_beat.raw();
        anchor_source_beat
            .raw()
            .checked_add(elapsed)
            .map(|pos| BeatTime::from_raw(pos.min(pass_source_end.raw())))
            .ok_or("console midi take source position overflow")
    }

    pub(super) fn grid_frame(&self, beat: BeatTime) -> Result<u64, &'static str> {
        if let MidiTakeTarget::NewSession { clock_anchor, .. } = &self.target {
            return anchored_beat_to_frame(&self.tempo, *clock_anchor, beat);
        }
        let MidiTakeTarget::ExistingSession {
            clock_anchor,
            anchor_perf_beat,
            anchor_source_beat,
            ..
        } = &self.target
        else {
            return self.tempo.beat_to_frame(beat).map_err(|e| e.0);
        };
        let perf = beat
            .raw()
            .checked_sub(anchor_source_beat.raw())
            .and_then(|offset| anchor_perf_beat.raw().checked_add(offset))
            .ok_or("console midi performance position overflow")?;
        anchored_beat_to_frame(&self.tempo, *clock_anchor, BeatTime::from_raw(perf))
    }
    pub(super) fn latest_grid_onset(
        &self,
        clip_start: BeatTime,
        clip_end: u64,
        effective_end_frame: u64,
    ) -> Result<Option<u64>, &'static str> {
        if self.input_grid.is_off() {
            return Ok(None);
        }
        // A nearest landmark at the exclusive edge must leave a valid final
        // output frame. The clip's validated extent guarantees nonzero bounds.
        let latest = self
            .grid_beat(effective_end_frame - 1)
            .map_err(|_| "midi input grid cannot project the clip edge")?
            .raw()
            .max(clip_start.raw())
            .min(clip_end - 1);
        Ok(Some(latest))
    }

    pub(super) fn quantize_span(
        &self,
        first: BeatTime,
        last: BeatTime,
        clip_start: BeatTime,
        clip_end: u64,
        effective_end_frame: u64,
        latest: Option<u64>,
    ) -> Result<(BeatTime, BeatTime), &'static str> {
        let Some(latest) = latest else {
            return Ok((first, last));
        };
        let first = first.raw().clamp(clip_start.raw(), clip_end);
        let last = last.raw().clamp(clip_start.raw(), clip_end);
        let duration = last
            .checked_sub(first)
            .filter(|duration| *duration > 0)
            .ok_or("recorded midi note has no positive audible duration")?;
        let snapped = self
            .input_grid
            .snap_beat(&self.tempo, BeatTime::from_raw(first))
            .map_err(|_| "midi input grid cannot project this note")?;
        let start = if matches!(&self.target, MidiTakeTarget::NewSession { .. }) {
            hex_engine::midi_capture::replay::cell_onset(
                first,
                snapped.raw(),
                clip_start.raw(),
                latest,
            )
        } else {
            snapped.raw().clamp(clip_start.raw(), latest)
        };
        let mut end = start
            .checked_add(duration)
            .map_or(clip_end, |end| end.min(clip_end));
        let start_frame = self
            .grid_frame(BeatTime::from_raw(start))
            .map_err(|_| "quantized midi onset exceeds frame range")?;
        if self
            .grid_frame(BeatTime::from_raw(end))
            .map_err(|_| "quantized midi end exceeds frame range")?
            <= start_frame
        {
            // Moving across a faster tempo seam can shrink a positive musical
            // duration below one frame. Extend only that otherwise invalid gate.
            let next = start_frame
                .checked_add(1)
                .filter(|frame| *frame <= effective_end_frame)
                .ok_or("quantized midi note has no output frame inside the clip")?;
            end = self
                .grid_beat(next)
                .map_err(|_| "quantized midi duration cannot be projected")?
                .raw()
                .min(clip_end);
            if end <= start
                || self
                    .grid_frame(BeatTime::from_raw(end))
                    .map_err(|_| "quantized midi end exceeds frame range")?
                    <= start_frame
            {
                return Err("quantized midi note has no positive output duration");
            }
        }
        Ok((BeatTime::from_raw(start), BeatTime::from_raw(end)))
    }
}
