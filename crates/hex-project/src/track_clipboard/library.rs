//! Reusable files carry a single root. Their content goes through ordinary
//! track paste so media admission, fresh identities and history stay atomic.
use super::*;
use crate::{BeatTime, ClipGroupContent, TrackContent};
use std::path::Path;

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Placement {
    pub(super) existing: Option<TrackId>,
    pub(super) start: Option<BeatTime>,
    pub(super) restore_chain: bool,
}

impl ClipGroupContent {
    /// Move a saved clip in the destination clock, preserving its source window.
    pub fn at_library_beat(&self, start: BeatTime, tempo: &TempoMap) -> Result<Self, Invalid> {
        match self {
            Self::Audio(audio) => Ok(Self::Audio(
                audio.moved_to(tempo.beat_to_frame(start)?, tempo)?,
            )),
            Self::Midi(midi) => {
                crate::midi::validate_clip(start, midi.length())?;
                let mut moved = midi.clone();
                moved.start = start;
                Ok(Self::Midi(moved))
            }
        }
    }
}

impl Track {
    pub(super) fn library_clip(&self) -> Result<ClipGroupContent, Invalid> {
        match (self.clips(), self.midi_clips()) {
            ([audio], []) => Ok(ClipGroupContent::Audio(audio.clone())),
            ([], [midi]) => Ok(ClipGroupContent::Midi(midi.clone())),
            _ => Err(Invalid("expected a single saved clip")),
        }
    }
}

impl Project {
    /// Prepare a detached clip for repeated placement previews. Rate conversion
    /// and tempo retiming run once, before the pointer starts moving it.
    pub fn library_clip_for_tempo(&self, tempo: &TempoMap) -> Result<ClipGroupContent, Invalid> {
        let converted = self.at_sample_rate(tempo.sample_rate())?;
        let [original] = converted.tracks() else {
            return Err(Invalid("expected a single saved track"));
        };
        let mut track = original.clone();
        crate::project_tempo::retime_track(
            &mut track,
            original.clips(),
            &converted.tempo_map,
            tempo,
        )?;
        track.library_clip()
    }

    /// Save a track with the sound it plays, even if the group normally
    /// owns that instrument. Only the detached copy changes receiver.
    pub fn library_track_as_project(
        &self,
        track: TrackId,
        base: &Path,
    ) -> Result<Project, Invalid> {
        if self.group_instrument_owner(track).is_some() {
            let source = self
                .track(track)
                .and_then(Track::source_id)
                .ok_or(Invalid("missing shared instrument"))?;
            let mut standalone = self.clone();
            standalone.set_native_source_receiver(source, Some(track))?;
            return standalone.track_as_project(track, base);
        }
        self.track_as_project(track, base)
    }

    /// Isolate one editable clip and the devices that play it. Keep the
    /// original timeline anchor for preview with the authored automation.
    /// Repeats reference the source once, regardless of placement length.
    pub fn clip_as_project(
        &self,
        track: TrackId,
        id: ClipId,
        base: &Path,
    ) -> Result<Project, Invalid> {
        let row = self
            .track(track)
            .filter(|row| !row.is_group())
            .ok_or(Invalid("choose a clip on an ordinary track"))?;
        let clip = if let Some(audio) = row.clips().iter().find(|c| c.id() == id) {
            ClipGroupContent::Audio(audio.clone())
        } else if let Some(midi) = row.midi_clips().iter().find(|c| c.id() == id) {
            ClipGroupContent::Midi(midi.clone())
        } else {
            let cell = self
                .session_cells()
                .iter()
                .find(|c| c.track() == track && c.content().clip_id() == Some(id))
                .ok_or(Invalid("clip no longer belongs to this track"))?;
            self.preview_console_clip_in_arrangement(
                track,
                cell.scene(),
                id,
                track,
                BeatTime::ZERO,
            )?
            .content
        };
        let mut content = TrackContent::default();
        match clip {
            ClipGroupContent::Audio(c) => content.audio_clips.push(c),
            ClipGroupContent::Midi(c) => content.midi_clips.push(c),
        }
        let mut source = self.clone();
        let row = source.track_mut(track)?;
        row.content = content.into();
        row.frozen = None;
        row.muted = false;
        row.soloed = false;
        row.solo_locked = false;
        source.session = Default::default();
        source.library_track_as_project(track, base)
    }

    /// Prepare a single-root library file. A clip takes the drop beat while
    /// a complete track retains its arrangement and scene positions. Existing
    /// tracks keep their identity, mixer, routing and any sound already there.
    pub fn prepare_library_transfer(
        &self,
        source: &Project,
        base: &Path,
        existing: Option<TrackId>,
        clip_start: Option<BeatTime>,
    ) -> Result<TrackClipboard, Invalid> {
        let root = source
            .tracks()
            .first()
            .ok_or(Invalid("empty library file"))?;
        if source.track_hierarchy()?.rows()[0].subtree_range().end != source.tracks().len() {
            return Err(Invalid("library file has multiple root tracks"));
        }
        if clip_start.is_some()
            && (root.is_group()
                || !source.session_cells().is_empty()
                || root.clips().len() + root.midi_clips().len() != 1)
        {
            return Err(Invalid("expected a single saved clip"));
        }
        let restore_chain = if let Some(id) = existing {
            if root.is_group() {
                return Err(Invalid("drop a saved group between tracks"));
            }
            self.library_track_is_blank(id)?
        } else {
            true
        };
        let placement = Placement {
            existing,
            start: clip_start,
            restore_chain,
        };
        let copy = self.transfer_track(source, root.id(), base, Some(placement))?;
        if existing.is_some()
            && !restore_chain
            && root.clips().is_empty()
            && root.midi_clips().is_empty()
            && copy.cells.is_empty()
        {
            return Err(Invalid("drop a device-only track on an empty track"));
        }
        Ok(copy)
    }

    fn library_track_is_blank(&self, id: TrackId) -> Result<bool, Invalid> {
        let row = self
            .track(id)
            .filter(|t| !t.is_group() && !t.is_frozen())
            .ok_or(Invalid("choose an unfrozen ordinary track"))?;
        Ok(row.ordered_device_chain().next().is_none()
            && row.clips().is_empty()
            && row.midi_clips().is_empty()
            && !self
                .session_cells()
                .iter()
                .any(|cell| cell.track() == id && cell.content().clip_id().is_some()))
    }
}

impl Placement {
    pub(super) fn merge(
        self,
        project: &mut Project,
        id: TrackId,
        mut source: Track,
    ) -> Result<(), Invalid> {
        if project.library_track_is_blank(id)? != self.restore_chain {
            return Err(Invalid("destination changed during import"));
        }
        let row = project.track_mut(id)?;
        if self.restore_chain {
            row.devices = std::mem::take(&mut source.devices);
            row.out_device_count = source.out_device_count;
            row.midi_processors = std::mem::take(&mut source.midi_processors);
            row.instrument = source.instrument.take();
            row.instrument_position = source.instrument_position;
            row.processing_bypassed = source.processing_bypassed;
        }
        row.content
            .audio_clips
            .append(&mut source.content.audio_clips);
        row.content
            .midi_clips
            .append(&mut source.content.midi_clips);
        Ok(())
    }
}
