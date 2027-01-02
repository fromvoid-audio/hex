//! Disposable Arrangement projection of one Console source. Existing finite
//! export owns all DSP, device resources and bounded release capture. Only this
//! private projection forces activation; adoption retains the authored flag.
use super::*;
use hex_project::{
    BounceSource, ClipSnapshot, MidiClipSnapshot, SessionCellContent, TrackContentSnapshot,
};

/// Linked MIDI keeps its events in the shared source inventory. A private
/// Arrangement placement must carry either that link or inline events.
pub(crate) fn console_midi_clip(
    project: &Project,
    clip: &hex_project::SessionMidiClip,
    length: hex_project::BeatTime,
) -> MidiClipSnapshot {
    let source = clip.source();
    let (notes, expression_lanes) = if project.clip_alias(clip.id()).is_some() {
        (Vec::new(), Vec::new())
    } else {
        (
            source
                .notes()
                .iter()
                .map(hex_project::MidiNoteSnapshot::from)
                .collect(),
            source.expression_lanes().to_vec(),
        )
    };
    MidiClipSnapshot {
        active: true,
        name: clip.name().to_owned(),
        flavor: clip.flavor(),
        id: clip.id().value(),
        content_view: clip.content_view(),
        one_shot_boundary: source.one_shot_boundary(),
        pattern_mode: source.pattern_mode(),
        generator: source.generator().cloned(),
        pattern_lengths: source.pattern_lengths().to_vec(),
        playback_offset_raw: clip.playback_offset().raw(),
        volume: clip.volume().clone(),
        start_raw: 0,
        length_raw: length.raw(),
        source_length_raw: source.source_length().raw(),
        source_start_raw: source.source_start().raw(),
        loop_start_raw: source.loop_start().raw(),
        loop_end_raw: source.loop_end().raw(),
        looping: source.looping(),
        notes,
        expression_lanes,
    }
}

pub(super) fn content(
    project: &Project,
    item: &BounceTrack,
    next_id: &mut u64,
) -> Result<TrackContentSnapshot, String> {
    let BounceSource::Console { clip, .. } = item.source else {
        return Err("console bounce source is missing".into());
    };
    let cell = project
        .session_cells()
        .iter()
        .find(|cell| {
            cell.track() == item.track
                && match cell.content() {
                    SessionCellContent::Midi(c) => c.id() == clip,
                    SessionCellContent::Audio(c) => c.id() == clip,
                    SessionCellContent::Stop => false,
                }
        })
        .ok_or("console bounce cell changed")?;
    match cell.content() {
        SessionCellContent::Midi(c) => {
            let length = c.bounce_length().map_err(|e| e.to_string())?;
            Ok(TrackContentSnapshot::Hybrid {
                audio_clips: Vec::new(),
                midi_clips: vec![console_midi_clip(project, c, length)],
            })
        }
        SessionCellContent::Audio(c) => {
            if let Some(body) = c.placement() {
                // Retain the tempo context of the original placement during offline rendering.
                let mut clip = body.retained_snapshot();
                clip.active = true;
                return Ok(TrackContentSnapshot::Hybrid {
                    audio_clips: vec![clip],
                    midi_clips: Vec::new(),
                });
            }
            let mut clips = Vec::new();
            let first_end = c.loop_range().map_or(c.source_end(), |range| range.end());
            let first_length = first_end - c.source_start();
            let make = |id, start, offset, length| -> Result<ClipSnapshot, String> {
                Ok(ClipSnapshot {
                    active: true,
                    name: c.name().to_owned(),
                    flavor: c.flavor(),
                    id,
                    asset: c.asset().value(),
                    start,
                    duration: length,
                    source_offset: offset,
                    source_length: length,
                    looping: false,
                    source_phase: 0,
                    gain: c.gain(),
                    edit: None,
                    fade: hex_project::ClipFade::neutral(length).map_err(|e| e.to_string())?,
                })
            };
            clips.push(make(c.id().value(), 0, c.source_start(), first_length)?);
            if let Some(range) = c.loop_range() {
                let id = *next_id;
                *next_id = next_id
                    .checked_add(1)
                    .ok_or("console projection identity overflows")?;
                clips.push(make(
                    id,
                    first_length,
                    range.start(),
                    range.end() - range.start(),
                )?);
            }
            Ok(TrackContentSnapshot::Hybrid {
                audio_clips: clips,
                midi_clips: Vec::new(),
            })
        }
        SessionCellContent::Stop => Err("console bounce source is a stop cell".into()),
    }
}
