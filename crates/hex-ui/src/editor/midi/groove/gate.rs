//! Copy rhythmic articulation into an editable clip-volume curve.
//! Both sources retain exact Q32 onset times independently of groove slots.
use super::{BeatTime, ClipId, Invalid, Template};
use hex_project::{Command, MAX_AUDIO_POINTS, MAX_MIDI_VOLUME_POINTS_PER_CLIP, Project};

impl Template {
    pub(super) fn gate(&self, project: &Project, clip: ClipId) -> Result<Command, Invalid> {
        if project.clip_alias(clip).is_some() {
            return Err(Invalid("unlink the destination before applying rhythm"));
        }
        let mut points = Vec::new();
        if let Some(target) = project.midi_clip(clip) {
            let play = target.source_playback()?;
            if play.playback_reversed() || target.content_view().is_some() {
                return Err(Invalid("consolidate the midi clip before applying rhythm"));
            }
            let start = play
                .source_phase_at_elapsed(BeatTime::ZERO)
                .ok_or(Invalid("empty midi playback range"))?
                .raw();
            let end = play
                .initial_end()
                .raw()
                .min(start.saturating_add(target.length().raw()));
            if let Some((lo, hi)) = play.loop_range()
                && (lo.raw() != start || hi.raw() != end)
                && target.length().raw() > end.saturating_sub(start)
            {
                return Err(Invalid(
                    "consolidate the partial loop before applying rhythm",
                ));
            }
            self.envelope(end.saturating_sub(start), |time, gain| {
                points.push((start + time, gain));
                Ok(())
            })?;
        } else {
            let audio = project
                .clip(clip)
                .ok_or(Invalid("missing destination clip"))?;
            if audio.audio_edit().is_some() || audio.looping() || audio.source_phase() != 0 {
                return Err(Invalid(
                    "apply rhythm needs plain audio · bounce the clip first",
                ));
            }
            let tempo = project.tempo_map();
            let origin = tempo.frame_to_beat(audio.start())?.raw();
            let end = tempo
                .frame_to_beat(
                    audio
                        .start()
                        .checked_add(audio.duration())
                        .ok_or(Invalid("clip end overflow"))?,
                )?
                .raw();
            self.envelope(end.saturating_sub(origin), |time, gain| {
                let frame = tempo
                    .beat_to_frame(BeatTime::from_raw(origin + time))?
                    .saturating_sub(audio.start())
                    .min(audio.duration());
                let source = audio
                    .source_offset()
                    .checked_add(frame)
                    .ok_or(Invalid("clip offset overflow"))?;
                if points.last().is_some_and(|p| p.0 >= source) {
                    return Err(Invalid("rhythm hits are too close for this sample rate"));
                }
                points.push((source, gain));
                Ok(())
            })?;
        }
        crate::editor::clip_automation::rhythm_command(project, clip, &points)
    }

    fn envelope(
        &self,
        length: u64,
        mut emit: impl FnMut(u64, f64) -> Result<(), Invalid>,
    ) -> Result<(), Invalid> {
        let peak = self
            .gates
            .values()
            .map(|g| g.1)
            .max()
            .ok_or(Invalid("no rhythm hits"))?;
        let limit = MAX_AUDIO_POINTS.min(MAX_MIDI_VOLUME_POINTS_PER_CLIP);
        if self.cycle == 0 || length == 0 || length.div_ceil(self.cycle) > limit as u64 {
            return Err(Invalid("choose a shorter destination for this rhythm"));
        }
        let mut count = 0;
        let mut last = None;
        let mut point = |time, gain| {
            if last == Some(time) {
                return Ok(());
            }
            if count >= limit {
                return Err(Invalid(
                    "rhythm exceeds clip volume limits · split the clip first",
                ));
            }
            emit(time, gain)?;
            count += 1;
            last = Some(time);
            Ok(())
        };
        point(0, 0.)?;
        let mut sounded = false;
        for i in 0..length.div_ceil(self.cycle) {
            let base = i * self.cycle;
            let remaining = (length - base).min(self.cycle);
            let mut hits = self.gates.range(..remaining).peekable();
            while let Some((&at, &(duration, velocity))) = hits.next() {
                let next = hits.peek().map_or(remaining, |hit| *hit.0);
                let width = duration.min(next - at);
                if width < 2 {
                    return Err(Invalid("rhythm hit is too short"));
                }
                let edge = (BeatTime::ONE.raw() / 128).min(width / 2);
                let start = base + at;
                let end = start + width;
                let gain = f64::from(velocity) / f64::from(peak);
                point(start, 0.)?;
                point(start + edge, gain)?;
                point(end - edge, gain)?;
                point(end, 0.)?;
                sounded = true;
            }
        }
        if !sounded {
            return Err(Invalid("no rhythm hits inside destination"));
        }
        point(length, 0.)
    }
}
