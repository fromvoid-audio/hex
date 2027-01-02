//! Write what a Console performance played into the Arrangement as one edit.

use crate::{
    AudioClipEdit, AudioDomainClock, AudioViewMode, AudioViewPlacement, BeatTime, Clip,
    ClipGroupContent, ClipGroupPreview, ClipId, Created, Invalid, MidiClip, Project,
    SessionAudioClip, SessionMidiClip, TempoMap, TrackId, console_to_arrangement::audio_placement,
};
use std::sync::Arc;

/// What one track played in the Arrangement frames `start..end`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConsoleTake {
    pub track: TrackId,
    pub start: u64,
    pub end: u64,
    /// The Console clip that played, or `None` where the track was stopped.
    pub clip: Option<ConsoleTakeClip>,
}

/// A Console clip and how long it had been playing when its take starts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ConsoleTakeClip {
    pub id: ClipId,
    pub elapsed: ConsoleElapsed,
}

/// Playing time since launch, on the clock of the clip's kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConsoleElapsed {
    Audio(u64),
    /// Preserve the performance origin when Arrangement has wrapped.
    LoopedAudio {
        launch_frame: u64,
        frame: u64,
        region: (u64, u64),
    },
    Midi(BeatTime),
}

/// The beat of a frame. A frame that a 32nd or triplet grid line rounds to
/// returns that line, so clips launched on the grid stay exactly on it.
pub fn grid_beat_at_frame(tempo: &TempoMap, frame: u64) -> Result<BeatTime, Invalid> {
    const DIVISIONS: u64 = 96;
    let beat = tempo.frame_to_beat(frame)?;
    let line = u128::from(beat.raw()) * u128::from(DIVISIONS) + u128::from(BeatTime::ONE.raw() / 2);
    let line = u64::try_from(line / u128::from(BeatTime::ONE.raw()))
        .map_err(|_| Invalid("beat position exceeds the grid"))?;
    let line = BeatTime::from_ratio(line, DIVISIONS)?;
    Ok(if tempo.beat_to_frame(line) == Ok(frame) {
        line
    } else {
        beat
    })
}

impl Project {
    /// Capacity before any cuts or splits made by an Arrangement edit.
    pub fn remaining_clip_slots(&self) -> usize {
        crate::MAX_CLIPS.saturating_sub(crate::midi::clip_count(self))
    }

    /// Replace each take's range with the clip that played there. Takes on one
    /// track must not overlap. Automation and the Console stay unchanged.
    pub(crate) fn place_console_performance(
        &mut self,
        takes: &[ConsoleTake],
    ) -> Result<Created, Invalid> {
        let mut cuts = Vec::new();
        cuts.try_reserve_exact(takes.len())
            .map_err(|_| Invalid("could not reserve recorded clips"))?;
        let mut placements = Vec::new();
        for take in takes {
            if self
                .track(take.track)
                .is_none_or(|track| track.is_group() || track.is_frozen())
            {
                return Err(Invalid("a recorded track is no longer available"));
            }
            cuts.push((take.track, take.start, take.end));
            if let Some(clip) = take.clip {
                self.push_take(take, clip, &mut placements)?;
            }
        }
        cuts.sort_unstable();
        if cuts
            .windows(2)
            .any(|pair| pair[0].0 == pair[1].0 && pair[1].1 < pair[0].2)
        {
            return Err(Invalid("recorded clips overlap on one track"));
        }
        if cuts.is_empty() {
            return Ok(Created::None);
        }
        let created = crate::clip_group::place_batch(self, placements, &cuts)?;
        crate::clip_group::validate_replacement(self)?;
        Ok(created)
    }

    fn push_take(
        &self,
        take: &ConsoleTake,
        clip: ConsoleTakeClip,
        placements: &mut Vec<ClipGroupPreview>,
    ) -> Result<(), Invalid> {
        if !self
            .session_cells()
            .iter()
            .any(|cell| cell.track() == take.track && cell.clip_id() == Some(clip.id))
        {
            return Err(Invalid("a recorded console clip no longer exists"));
        }
        let mut push = |content| {
            placements.push(ClipGroupPreview {
                track: take.track,
                content,
            });
        };
        match clip.elapsed {
            ConsoleElapsed::Audio(_) | ConsoleElapsed::LoopedAudio { .. } => {
                let audio = self
                    .session_audio_clip(clip.id)
                    .ok_or(Invalid("a recorded console clip no longer exists"))?;
                for clip in audio_take(self, audio, take.start, take.end, clip.elapsed)? {
                    push(ClipGroupContent::Audio(clip));
                }
            }
            ConsoleElapsed::Midi(elapsed) => {
                let midi = self
                    .session_midi_clip(clip.id)
                    .ok_or(Invalid("a recorded console clip no longer exists"))?;
                if let Some(clip) = midi_take(self, midi, take.start, take.end, elapsed)? {
                    push(ClipGroupContent::Midi(clip));
                }
            }
        }
        Ok(())
    }
}

/// Lift a cursor through the active Arrangement loop without walking previous passes.
fn performance_beat(
    tempo: &TempoMap,
    frame: u64,
    (start, end): (u64, u64),
) -> Result<u64, Invalid> {
    let length = end
        .checked_sub(start)
        .filter(|n| *n > 0)
        .ok_or(Invalid("empty performance loop"))?;
    if frame < end {
        return Ok(tempo.frame_to_beat(frame)?.raw());
    }
    let period = tempo
        .frame_to_beat(end)?
        .raw()
        .checked_sub(tempo.frame_to_beat(start)?.raw())
        .filter(|n| *n > 0)
        .ok_or(Invalid("empty performance beat loop"))?;
    let elapsed = frame - start;
    let local = tempo.frame_to_beat(start + elapsed % length)?.raw();
    (elapsed / length)
        .checked_mul(period)
        .and_then(|n| local.checked_add(n))
        .ok_or(Invalid("performance beat exceeds timeline"))
}

/// At most two clips: the part before a loop, then the loop.
fn audio_take(
    project: &Project,
    audio: &SessionAudioClip,
    start: u64,
    end: u64,
    clock: ConsoleElapsed,
) -> Result<Vec<Clip>, Invalid> {
    let elapsed = match clock {
        ConsoleElapsed::Audio(frames) => frames,
        ConsoleElapsed::LoopedAudio {
            frame,
            launch_frame,
            ..
        } => frame
            .checked_sub(launch_frame)
            .ok_or(Invalid("audio launch follows the take"))?,
        ConsoleElapsed::Midi(_) => return Err(Invalid("audio take needs an audio clock")),
    };
    let duration = end
        .checked_sub(start)
        .filter(|duration| *duration > 0)
        .ok_or(Invalid("a recorded clip has no length"))?;
    let position = audio
        .source_start()
        .checked_add(elapsed)
        .ok_or(Invalid("a recorded clip exceeds the timeline"))?;
    let once_end = audio.loop_range().map_or(audio.source_end(), |range| {
        if range.period().is_some() && audio.source_start() > range.start() {
            // A pickup inside a recorded loop plays the remaining suffix at
            // the source rate before the first full beat interval.
            range.end()
        } else {
            range.start()
        }
    });
    let once = once_end.saturating_sub(position).min(duration);
    let mut clips = Vec::new();
    if once > 0 {
        let clip = audio_placement(audio, start, position, once_end - position, once)?;
        crate::audio_edit::validate_clip(project, &clip)?;
        clips.push(clip);
    }
    if let Some(range) = audio.loop_range()
        && once < duration
    {
        if let Some(period) = range.period() {
            let at = start + once;
            let tempo = project.tempo_map();
            let beat = grid_beat_at_frame(tempo, at)?;
            let duration = grid_beat_at_frame(tempo, end)?
                .raw()
                .checked_sub(beat.raw())
                .filter(|n| *n > 0)
                .ok_or(Invalid("recorded audio interval is too short"))?;
            let since_cycle = position
                .checked_add(once)
                .and_then(|n| n.checked_sub(once_end))
                .ok_or(Invalid("audio pickup exceeds its source"))?;
            let phase = match clock {
                ConsoleElapsed::LoopedAudio { frame, region, .. } => {
                    let now = frame
                        .checked_add(once)
                        .ok_or(Invalid("recorded audio exceeds timeline"))?;
                    let first = now
                        .checked_sub(since_cycle)
                        .ok_or(Invalid("recorded audio needs a launch beat"))?;
                    let current = performance_beat(tempo, now, region)?;
                    let first = performance_beat(tempo, first, region)?;
                    current
                        .checked_sub(first)
                        .ok_or(Invalid("recorded audio launch follows the take"))?
                }
                _ => {
                    let launch = i128::from(at) - i128::from(since_cycle);
                    let initial = if let Ok(frame) = u64::try_from(launch) {
                        i128::from(grid_beat_at_frame(tempo, frame)?.raw())
                    } else {
                        crate::audio_projection_beat(tempo, launch)?
                    };
                    u64::try_from(i128::from(beat.raw()) - initial)
                        .map_err(|_| Invalid("recorded audio phase exceeds timeline"))?
                }
            };
            clips.push(crate::console_to_arrangement::recorded_audio(
                audio,
                at,
                project,
                range,
                period,
                Some((BeatTime::from_raw(phase), BeatTime::from_raw(duration))),
            )?);
            return Ok(clips);
        }
        let source_length = audio.source_end() - range.start();
        let mut clip = audio_placement(
            audio,
            start + once,
            range.start(),
            source_length,
            source_length,
        )?;
        let period = range.end() - range.start();
        let mut edit = AudioClipEdit::capture(&clip);
        edit.view_start = 0;
        edit.view_end = period;
        edit.placement = Some(AudioViewPlacement {
            mode: AudioViewMode::Repeat,
            outer_length: AudioDomainClock::Frames(duration - once),
            cycle_phase: (position + once - range.start()) % period,
        });
        clip.edit = Some(Arc::new(edit));
        crate::audio_edit::project_clip(&mut clip, project.tempo_map())?;
        crate::audio_edit::validate_clip(project, &clip)?;
        clips.push(clip);
    }
    Ok(clips)
}

fn midi_take(
    project: &Project,
    midi: &SessionMidiClip,
    start: u64,
    end: u64,
    elapsed: BeatTime,
) -> Result<Option<MidiClip>, Invalid> {
    let tempo = project.tempo_map();
    let start = grid_beat_at_frame(tempo, start)?;
    let length = grid_beat_at_frame(tempo, end)?
        .raw()
        .checked_sub(start.raw())
        .filter(|length| *length > 0)
        .ok_or(Invalid("a recorded clip has no length"))?;
    let source = midi.source();
    let pass = source
        .effective_end()
        .raw()
        .checked_sub(source.source_start().raw())
        .ok_or(Invalid("a recorded console clip has no content"))?;
    let mut offset = midi
        .playback_offset()
        .raw()
        .checked_add(elapsed.raw())
        .ok_or(Invalid("a recorded clip exceeds the timeline"))?;
    let length = if source.looping() {
        // The same phase in the first repeat, so an hour-long loop stays readable.
        let period = source.loop_end().raw() - source.loop_start().raw();
        if offset > pass {
            offset = pass + (offset - pass) % period;
        }
        length
    } else {
        length.min(pass.saturating_sub(offset))
    };
    Ok((length > 0).then(|| MidiClip {
        content_view: None,
        active: midi.active(),
        playback_offset: BeatTime::from_raw(offset),
        name: Arc::clone(&midi.name),
        flavor: midi.flavor(),
        id: midi.id(),
        start,
        length: BeatTime::from_raw(length),
        volume: midi.volume().clone(),
        source: Arc::clone(&midi.source),
    }))
}

#[cfg(test)]
mod tests;
