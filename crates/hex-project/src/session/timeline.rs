//! Finite scene-local clip placements. Audio uses project frames,
//! MIDI uses quarter notes. The explicit span includes all silent time.
use crate::{BeatTime, ClipId, ElementColor, Invalid, Project, TrackContent, TrackId};
use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq)]
pub struct SceneTimeline {
    length: BeatTime,
    frames: u64,
    color: ElementColor,
    pub(crate) lanes: BTreeMap<TrackId, TrackContent>,
}

impl SceneTimeline {
    pub fn length(&self) -> BeatTime {
        self.length
    }
    pub fn frames(&self) -> u64 {
        self.frames
    }
    pub fn color(&self) -> ElementColor {
        self.color
    }
    pub fn lanes(&self) -> impl Iterator<Item = (TrackId, &TrackContent)> {
        self.lanes.iter().map(|(id, c)| (*id, c))
    }
    pub fn lane(&self, id: TrackId) -> Option<&TrackContent> {
        self.lanes.get(&id)
    }
    pub(crate) fn replace_lane(
        &mut self,
        track: TrackId,
        lane: TrackContent,
    ) -> Result<(), Invalid> {
        if lane.audio_clips.is_empty() && lane.midi_clips.is_empty() {
            self.lanes.remove(&track);
        } else {
            if lane.audio_clips.iter().any(|c| c.duration() > self.frames)
                || lane.midi_clips.iter().any(|c| c.length() > self.length)
            {
                return Err(Invalid("edited cell exceeds the scene length"));
            }
            self.lanes.insert(track, lane);
        }
        Ok(())
    }
    pub(crate) fn new(
        length: BeatTime,
        frames: u64,
        color: ElementColor,
        lanes: BTreeMap<TrackId, TrackContent>,
    ) -> Result<Self, Invalid> {
        if length == BeatTime::ZERO || frames == 0 || lanes.len() > crate::MAX_TRACKS {
            return Err(Invalid("invalid scene span"));
        }
        for lane in lanes.values() {
            if lane.audio_clips.is_empty() && lane.midi_clips.is_empty() {
                return Err(Invalid("empty scene lane"));
            }
            for clip in &lane.audio_clips {
                if clip
                    .start()
                    .checked_add(clip.duration())
                    .is_none_or(|end| end > frames)
                {
                    return Err(Invalid("audio outside scene span"));
                }
            }
            for clip in &lane.midi_clips {
                if clip
                    .start()
                    .raw()
                    .checked_add(clip.length().raw())
                    .is_none_or(|end| end > length.raw())
                {
                    return Err(Invalid("midi outside scene span"));
                }
            }
        }
        Ok(Self {
            length,
            frames,
            color,
            lanes,
        })
    }
    pub(crate) fn capture(
        project: &mut Project,
        start: BeatTime,
        end: BeatTime,
        color: ElementColor,
    ) -> Result<Self, Invalid> {
        let from = project.tempo_map().beat_to_frame(start)?;
        let to = project.tempo_map().beat_to_frame(end)?;

        let mut lanes = BTreeMap::new();
        for track in project.tracks() {
            let mut lane = TrackContent::default();
            for original in track.clips() {
                let last = original
                    .start()
                    .checked_add(original.duration())
                    .ok_or(Invalid("audio end overflow"))?;
                if original.start() >= to || last <= from {
                    continue;
                }
                let mut clip = original.clone();
                if clip.start() < from {
                    clip = crate::edit::split_clip_at_tempo(
                        &clip,
                        from,
                        clip.id(),
                        project.tempo_map(),
                    )?
                    .1;
                }
                if last > to {
                    clip = crate::edit::split_clip_at_tempo(
                        &clip,
                        to,
                        clip.id(),
                        project.tempo_map(),
                    )?
                    .0;
                }
                clip.start -= from;
                lane.audio_clips.push(clip);
            }
            for original in track.midi_clips() {
                let last = original
                    .start()
                    .raw()
                    .checked_add(original.length().raw())
                    .ok_or(Invalid("midi end overflow"))?;
                if original.start() >= end || last <= start.raw() {
                    continue;
                }
                let mut clip = original.clone();
                if clip.start() < start {
                    crate::time_range::trim_midi_clip_edge(
                        &mut clip,
                        crate::TrimEdge::Left,
                        start,
                    )?;
                }
                if last > end.raw() {
                    crate::time_range::trim_midi_clip_edge(&mut clip, crate::TrimEdge::Right, end)?;
                }
                clip.start = BeatTime::from_raw(
                    clip.start
                        .raw()
                        .checked_sub(start.raw())
                        .ok_or(Invalid("midi starts before scene"))?,
                );
                lane.midi_clips.push(clip);
            }
            if !lane.audio_clips.is_empty() || !lane.midi_clips.is_empty() {
                lanes.insert(track.id(), lane);
            }
        }
        let mut timeline = Self::new(
            BeatTime::from_raw(end.raw() - start.raw()),
            to - from,
            color,
            lanes,
        )?;
        timeline.assign_ids(project)?;
        Ok(timeline)
    }
    pub(super) fn assign_ids(&mut self, project: &mut Project) -> Result<(), Invalid> {
        let mut clips = crate::MAX_CLIPS.saturating_sub(crate::midi::clip_count(project));
        let mut notes =
            crate::midi_note_capacity().saturating_sub(crate::midi::note_count(project));
        for lane in self.lanes.values_mut() {
            clips = clips
                .checked_sub(lane.audio_clips.len() + lane.midi_clips.len())
                .ok_or(Invalid("scene exceeds clip limit"))?;
            for clip in &mut lane.audio_clips {
                clip.id = ClipId(project.allocate_id()?);
            }
            for clip in &mut lane.midi_clips {
                notes = notes
                    .checked_sub(clip.notes().len())
                    .ok_or(Invalid("scene exceeds note limit"))?;
                (clip.id, clip.source) = project.copy_midi_source(&clip.source)?;
            }
        }
        Ok(())
    }
}
impl Project {
    /// Prepare a detached scene candidate for control-side playback preparation.
    /// No edit is published until the caller can admit the complete scene.
    pub fn with_captured_scene(
        &self,
        section: crate::SectionId,
        before: Option<crate::SceneId>,
    ) -> Result<(Self, crate::SceneId), Invalid> {
        let source = self
            .arrangement_section(section)
            .ok_or(Invalid("missing arrangement scene"))?;
        let mut candidate = self.clone();
        let timeline =
            SceneTimeline::capture(&mut candidate, source.start(), source.end(), source.color())?;
        let crate::Created::Scene(scene) = super::apply(
            &mut candidate,
            crate::ClipCommand::InsertScene {
                before,
                name: source.name().to_owned(),
            },
        )?
        else {
            return Err(Invalid("scene copy did not create a scene"));
        };
        let target = candidate
            .session
            .scenes
            .iter_mut()
            .find(|s| s.id == scene)
            .ok_or(Invalid("missing captured scene"))?;
        target.timeline = Some(std::sync::Arc::new(timeline));
        Ok((candidate, scene))
    }

    pub(crate) fn scene_lanes(&self) -> impl Iterator<Item = &TrackContent> {
        self.scenes()
            .iter()
            .filter_map(|s| s.timeline())
            .flat_map(|t| t.lanes.values())
    }
}
