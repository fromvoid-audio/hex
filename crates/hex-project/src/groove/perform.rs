//! Control-side performance shared by clip playback and destructive commit.
use super::*;
use crate::{ClipGain, ClipId, MidiNote, MidiSourcePlayback};
use std::collections::{BTreeMap, BTreeSet};

struct Pattern {
    step: u64,
    count: u64,
    hits: BTreeMap<u64, (i128, u8)>,
    peak: u8,
    settings: GrooveSettings,
}

fn nearest(raw: u64, step: u64) -> u64 {
    raw / step + u64::from(raw % step >= step / 2)
}

impl Pattern {
    fn new(groove: &Groove) -> Self {
        let settings = groove.settings;
        let step = BeatTime::ONE.raw() * 4 / u64::from(settings.base);
        let count = nearest(groove.cycle.raw(), step).max(1);
        let mut hits = BTreeMap::new();
        let mut peak = 1;
        for &(at, velocity) in groove.hits.iter() {
            let line = nearest(at.raw(), step);
            let delta = i128::from(at.raw()) - i128::from(line) * i128::from(step);
            let hit = hits.entry(line % count).or_insert((0, 0));
            if velocity > hit.1 {
                *hit = (delta, velocity);
            }
            peak = peak.max(velocity);
        }
        Self {
            step,
            count,
            hits,
            peak,
            settings,
        }
    }

    fn perform(&self, raw: u64) -> (i128, Option<u8>) {
        let s = self.settings;
        let line = nearest(raw, self.step);
        let to_grid = i128::from(line) * i128::from(self.step) - i128::from(raw);
        let mut shift = to_grid * i128::from(s.quantize);
        let hit = self.hits.get(&(line % self.count));
        if let Some(&(offset, _)) = hit {
            shift += offset * i128::from(s.timing);
        }
        if s.random != 0 {
            // Keep simultaneous hits together and repeat the same variation on
            // every prepare and commit. At full strength the limit is 1/4 step.
            let mixed = (raw ^ (raw >> 32))
                .wrapping_add(1)
                .wrapping_mul(0x9e37_79b9_7f4a_7c15);
            let bipolar = i128::from(mixed >> 32) - (1 << 31);
            shift += bipolar * i128::from(self.step) * i128::from(s.random) / (1 << 33);
        }
        (shift / 100, hit.map(|h| h.1))
    }

    fn midi(&self, playback: MidiSourcePlayback, notes: &mut [MidiNote]) -> Result<(), Invalid> {
        // Keep original indices and channels. The next unedited gate and the
        // preceding performed gate bound the available space on each pitch.
        let mut indices: Vec<_> = (0..notes.len()).collect();
        indices.sort_unstable_by_key(|&i| (notes[i].pitch, notes[i].start));
        let mut end = [0; 128];
        for (pos, &i) in indices.iter().enumerate() {
            let note = &notes[i];
            let lane = usize::from(note.pitch);
            let start = note.start.raw();
            let duration = note.duration.raw();
            end[lane] = if note.active
                && let Some(hit) = playback.first_onset(note.start, note.duration)?
            {
                let (shift, accent) = self.perform(hit.timeline_start().raw());
                let next = indices
                    .get(pos + 1)
                    .map(|&j| &notes[j])
                    .filter(|n| n.pitch == note.pitch)
                    .map_or(playback.source_length().raw(), |n| n.start.raw());
                let direction = if playback.playback_reversed() { -1 } else { 1 };
                let latest = next.saturating_sub(duration).max(start);
                if end[lane] > latest {
                    return Err(Invalid("invalid groove note bounds"));
                }
                let desired = (i128::from(start) + direction * shift)
                    .clamp(i128::from(end[lane]), i128::from(latest));
                let delta = (desired - i128::from(start)) * direction;
                let moved = playback
                    .shifted_note_start(note, hit, delta)?
                    .unwrap_or(note.start);
                let note = &mut notes[i];
                note.start = moved;
                if let Some(target) = accent {
                    let amount = u32::from(self.settings.accent);
                    note.velocity = ((u32::from(note.velocity) * (100 - amount)
                        + u32::from(target) * amount
                        + 50)
                        / 100) as u8;
                }
                moved.raw() + duration
            } else {
                start + duration
            };
        }
        crate::midi_note_overwrite::validate_occupancy(notes)
    }

    fn audio(&self, project: &mut Project, id: ClipId) -> Result<(), Invalid> {
        let original = project
            .clip(id)
            .ok_or(Invalid("select an arrangement audio or midi clip"))?;
        let mut root = original.audio_event_root();
        let sequence = original.editable_audio_events_view()?;
        let mut next = (*sequence).clone();
        let tempo = project.tempo_map();
        let origin = tempo.frame_to_beat(original.start())?.raw();
        let offset = root.root_frame_at(root.view_start, tempo)?;
        // Only move whole events. A partial read across a window boundary
        // retains its original source, envelope and timing.
        let mut previous = root.view_start;
        for (i, event) in next.events.iter_mut().enumerate() {
            if event.start < root.view_start || event.end > root.view_end {
                previous = previous.max(event.end);
                continue;
            }
            if event.active {
                let local = root
                    .root_frame_at(event.start, tempo)?
                    .saturating_sub(offset);
                let frame = original
                    .start()
                    .checked_add(local)
                    .ok_or(Invalid("groove onset exceeds the timeline"))?;
                let raw = tempo.frame_to_beat(frame)?.raw().saturating_sub(origin);
                let (shift, accent) = self.perform(raw);
                if shift != 0 {
                    let beat = (i128::from(raw) + shift).max(0);
                    let beat = u64::try_from(i128::from(origin) + beat)
                        .map_err(|_| Invalid("groove beat exceeds the timeline"))?;
                    let target = tempo
                        .beat_to_frame(BeatTime::from_raw(beat))?
                        .saturating_sub(original.start());
                    let limit = sequence
                        .events
                        .get(i + 1)
                        .map_or(root.view_end, |n| n.start.min(root.view_end));
                    let length = event.length();
                    let latest = limit
                        .checked_sub(length)
                        .filter(|&p| p >= previous)
                        .ok_or(Invalid("invalid groove event bounds"))?;
                    let at = root
                        .signed_root_position_at(i128::from(offset) + i128::from(target), tempo)?;
                    event.start = at.clamp(i128::from(previous), i128::from(latest)) as u64;
                    event.end = event.start + length;
                }
                if let Some(target) = accent {
                    let mix = f64::from(self.settings.accent) / 100.;
                    let scale = 1. + mix * (f64::from(target) / f64::from(self.peak) - 1.);
                    let gain = event.gain.millidb() + (20000. * scale.log10()).round() as i32;
                    event.gain =
                        ClipGain::new(gain.clamp(ClipGain::MIN_MILLIDB, ClipGain::MAX_MILLIDB))?;
                }
            }
            previous = event.end;
        }
        if next == *sequence {
            return Ok(());
        }
        Arc::make_mut(&mut root.domain).events = Some(Arc::new(next));
        let mut candidate = original.clone();
        candidate.edit = Some(Arc::new(root));
        crate::audio_edit::validate_clip(project, &candidate)?;
        *project.clip_mut(id)? = candidate;
        Ok(())
    }
}

impl Project {
    pub(super) fn perform_groove(
        &mut self,
        groove: &Groove,
        clips: &[ClipId],
    ) -> Result<(), Invalid> {
        if clips.is_empty()
            || clips.len() > crate::MAX_CLIPS
            || clips.iter().collect::<BTreeSet<_>>().len() != clips.len()
        {
            return Err(Invalid("choose distinct clips for the groove"));
        }
        let pattern = Pattern::new(groove);
        for &id in clips {
            if self.clip_alias(id).is_some() {
                return Err(Invalid(
                    "make the clip independent before applying a groove",
                ));
            }
            if let Some(clip) = self.midi_clip(id) {
                let playback = clip.source_playback()?;
                pattern.midi(playback, &mut self.midi_source_mut(id)?.notes)?;
            } else {
                pattern.audio(self, id)?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "perform_tests.rs"]
mod tests;
