//! Repeat a selection in one overwrite plan. Edge drags share a displacement,
//! while loop duplication preserves each original frame or beat length.
use super::{ClipGroupContent, ClipGroupPreview, batch, translated};
use crate::{
    AudioViewResizeOperation, BeatTime, Clip, ClipId, Created, Invalid, LoopStep, MidiClip,
    MidiClipLoopResize, MidiViewResizeOperation, Project, TempoMap, TrimEdge,
};
use std::collections::BTreeSet;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RepeatEdge {
    edge: TrimEdge,
    frames: i64,
    midi_anchor: Option<(ClipId, BeatTime)>,
}

fn midi_edge(clip: &MidiClip, edge: TrimEdge) -> Result<BeatTime, Invalid> {
    match edge {
        TrimEdge::Left => Ok(clip.start()),
        TrimEdge::Right => clip
            .start()
            .raw()
            .checked_add(clip.length().raw())
            .map(BeatTime::from_raw)
            .ok_or(Invalid("midi edge overflow")),
    }
}

impl RepeatEdge {
    pub fn frames(edge: TrimEdge, frames: i64) -> Self {
        Self {
            edge,
            frames,
            midi_anchor: None,
        }
    }

    pub fn from_midi(
        clip: &MidiClip,
        edge: TrimEdge,
        beat: BeatTime,
        tempo: &TempoMap,
    ) -> Result<Self, Invalid> {
        let start = tempo.beat_to_frame(midi_edge(clip, edge)?)?;
        let end = tempo.beat_to_frame(beat)?;
        let frames = i64::try_from(i128::from(end) - i128::from(start))
            .map_err(|_| Invalid("repeat displacement overflow"))?;
        Ok(Self {
            edge,
            frames,
            midi_anchor: Some((clip.id(), beat)),
        })
    }

    pub fn preview_audio(self, project: &Project, clip: &Clip) -> Result<Clip, Invalid> {
        let delta = i128::from(self.frames);
        let operation = match self.edge {
            TrimEdge::Left => AudioViewResizeOperation::RepeatOuterStart {
                project_frame: translated(clip.start(), delta)?,
            },
            TrimEdge::Right => AudioViewResizeOperation::RepeatOuterEnd {
                project_frame: translated(
                    clip.start()
                        .checked_add(clip.duration())
                        .ok_or(Invalid("audio edge overflow"))?,
                    delta,
                )?,
            },
        };
        let asset = project
            .asset(clip.asset())
            .ok_or(Invalid("audio media missing"))?;
        crate::preview_audio_view_resize(
            clip,
            project.tempo_map(),
            asset.playback_frames(),
            operation,
        )
    }

    pub fn preview_midi(
        self,
        tempo: &TempoMap,
        clip: &MidiClip,
    ) -> Result<MidiClipLoopResize, Invalid> {
        let original = midi_edge(clip, self.edge)?;
        let beat = match self.midi_anchor {
            Some((id, beat)) if id == clip.id() => beat,
            _ if self.frames == 0 => original,
            _ => tempo.frame_to_beat(translated(
                tempo.beat_to_frame(original)?,
                i128::from(self.frames),
            )?)?,
        };
        clip.preview_loop_resize(match self.edge {
            TrimEdge::Left => MidiViewResizeOperation::RepeatOuterStart { beat },
            TrimEdge::Right => MidiViewResizeOperation::RepeatOuterEnd { beat },
        })
    }

    pub(crate) fn apply(
        self,
        project: &mut Project,
        selected: &BTreeSet<ClipId>,
    ) -> Result<Created, Invalid> {
        if let Some((id, beat)) = self.midi_anchor {
            let clip = project
                .midi_clip(id)
                .filter(|_| selected.contains(&id))
                .ok_or(Invalid("repeat anchor is missing"))?;
            if self != Self::from_midi(clip, self.edge, beat, project.tempo_map())? {
                return Err(Invalid("repeat anchor changed"));
            }
        }
        apply_selection(
            project,
            selected,
            |p, c| self.preview_audio(p, c),
            |tempo, c| self.preview_midi(tempo, c),
        )
    }
}

pub(crate) fn duplicate_loops(
    project: &mut Project,
    selected: &BTreeSet<ClipId>,
    mut steps: Vec<LoopStep>,
) -> Result<Created, Invalid> {
    if steps.len() != selected.len() {
        return Err(Invalid("loop steps do not match the selection"));
    }
    steps.sort_unstable_by_key(|step| step.clip());
    if !steps
        .iter()
        .map(|step| step.clip())
        .eq(selected.iter().copied())
    {
        return Err(Invalid("loop steps do not match the selection"));
    }
    let step = |id| {
        steps
            .binary_search_by_key(&id, |s| s.clip())
            .ok()
            .map(|i| steps[i])
    };
    apply_selection(
        project,
        selected,
        |project, clip| {
            let Some(LoopStep::Audio { frames, .. }) = step(clip.id()) else {
                return Err(Invalid("expected an audio loop step"));
            };
            let frames = i64::try_from(frames)
                .ok()
                .filter(|frames| *frames > 0)
                .ok_or(Invalid("invalid audio loop step"))?;
            RepeatEdge::frames(TrimEdge::Right, frames).preview_audio(project, clip)
        },
        |_, clip| {
            let Some(LoopStep::Midi { length, .. }) = step(clip.id()) else {
                return Err(Invalid("expected a midi loop step"));
            };
            let end = midi_edge(clip, TrimEdge::Right)?;
            let beat = end
                .raw()
                .checked_add(length.raw())
                .filter(|raw| *raw > end.raw())
                .map(BeatTime::from_raw)
                .ok_or(Invalid("invalid midi loop step"))?;
            clip.preview_loop_resize(MidiViewResizeOperation::RepeatOuterEnd { beat })
        },
    )
}

fn apply_selection(
    project: &mut Project,
    selected: &BTreeSet<ClipId>,
    audio: impl Fn(&Project, &Clip) -> Result<Clip, Invalid>,
    midi: impl Fn(&TempoMap, &MidiClip) -> Result<MidiClipLoopResize, Invalid>,
) -> Result<Created, Invalid> {
    let mut incoming = Vec::new();
    incoming
        .try_reserve_exact(selected.len())
        .map_err(|_| Invalid("could not reserve repeat selection"))?;
    for track in project.tracks() {
        for clip in track.clips().iter().filter(|c| selected.contains(&c.id())) {
            incoming.push(ClipGroupPreview {
                track: track.id(),
                content: ClipGroupContent::Audio(audio(project, clip)?),
            });
        }
        for clip in track
            .midi_clips()
            .iter()
            .filter(|c| selected.contains(&c.id()))
        {
            let next = midi(project.tempo_map(), clip)?;
            incoming.push(ClipGroupPreview {
                track: track.id(),
                content: ClipGroupContent::Midi(crate::midi_loop_resize::materialize(clip, next)),
            });
        }
    }
    // Exclude every original before applying overwrite to any destination.
    Ok(batch::apply(project, incoming, selected, false)?.created)
}
