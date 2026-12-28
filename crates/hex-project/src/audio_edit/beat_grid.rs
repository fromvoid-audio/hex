//! Apply a reviewed constant beat grid without cutting the source or its neighbours.
use super::*;
use crate::{ClipId, Project, Tempo};

impl Project {
    /// Share the exact Warp geometry and refusal rules between review and commit.
    /// The optional beat is measured in playback frames from the start of the asset.
    pub fn preview_audio_beat_grid(
        &self,
        id: ClipId,
        tempo: Tempo,
        first_beat_frame: Option<u64>,
    ) -> Result<Clip, Invalid> {
        let (track, original) = self
            .tracks()
            .iter()
            .find_map(|track| {
                track
                    .clips()
                    .iter()
                    .find(|c| c.id == id)
                    .map(|clip| (track, clip))
            })
            .ok_or(Invalid("select an arrangement audio clip"))?;
        let length = self
            .asset(original.asset)
            .ok_or(Invalid("audio media is missing"))?
            .playback_frames();
        let mut edit = original
            .audio_edit()
            .cloned()
            .unwrap_or_else(|| AudioClipEdit::capture(original));
        if self.clip_alias(id).is_some()
            || original.looping
            || original.source_phase != 0
            || original.source_offset != 0
            || original.source_length != length
            || edit.domain.source_offset != 0
            || edit.domain.source_length != length
            || edit.domain.events.is_some()
            || edit.domain.musical_event_source.is_some()
            || edit
                .domain
                .warp
                .as_ref()
                .is_some_and(|warp| warp.markers.len() > 2)
            || edit.content_view.is_some()
            || edit.placement.is_some()
            || edit.processing_projection.is_some()
            || edit.view_start != 0
            || edit.view_end != edit.domain.clock.length()
            || edit.repeat_period.is_some()
            || edit.placement_start_offset != 0
            || edit.placement_end_offset != 0
        {
            return Err(Invalid(
                "use a complete, unlinked recording without loops or interior warp markers",
            ));
        }
        let source = TempoMap::constant(self.sample_rate(), tempo)?;
        let beats = source.frame_to_beat(length)?;
        let map = self.tempo_map();
        let mut start = map.frame_to_beat(original.start)?;
        if let Some(frame) = first_beat_frame {
            if frame >= length {
                return Err(Invalid("first beat must be inside the recording"));
            }
            // Round the beat, not the clip edge. At the song origin advance one
            // beat if rounding down would discard any part of the introduction.
            let unit = BeatTime::ONE.raw();
            let phase = source.frame_to_beat(frame)?.raw() % unit;
            let position = start
                .raw()
                .checked_add(phase)
                .and_then(|n| n.checked_add(unit / 2))
                .ok_or(Invalid("beat alignment overflow"))?;
            let nearest = (position / unit) * unit;
            start = BeatTime::from_raw(nearest.checked_sub(phase).unwrap_or(unit - phase));
        }
        edit.anchor(original.start, map)?;
        let current = edit.domain.clock.length();
        stretch::retime(&mut edit, beats.raw(), current, original.start, map)?;
        edit.timing = AudioClipTiming::Musical(start);
        let domain = Arc::make_mut(&mut edit.domain);
        domain.warp_enabled = true;
        domain.sample_bpm = Some(tempo);
        domain.warp = Some(WarpSettings {
            mode: WarpMode::Tones { grain_ms: 40 },
            markers: vec![
                WarpMarker {
                    source_frame: 0,
                    beat: BeatTime::ZERO,
                },
                WarpMarker {
                    source_frame: length,
                    beat: beats,
                },
            ],
        });
        let mut clip = original.clone();
        clip.edit = Some(Arc::new(edit));
        commands::project_clip(&mut clip, map)?;
        commands::validate_clip(self, &clip)?;
        let end = clip.start + clip.duration;
        if track.clips().iter().any(|other| {
            other.id != id
                && other.start < end
                && other.start.saturating_add(other.duration) > clip.start
        }) || track
            .midi_clips_in_audio_overwrite(map, clip.start, end)?
            .next()
            .is_some()
        {
            return Err(Invalid("make room for the warped clip on this track"));
        }
        Ok(clip)
    }
}
