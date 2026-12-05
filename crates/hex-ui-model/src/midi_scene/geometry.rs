//! Piano-roll scene keys, note geometry types, and single-note projection.

use super::viewport::clamp_start;
use hex_project::{ClipId, NoteId};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SceneKey {
    pub generation: u64,
    pub revision: u64,
    pub clip: ClipId,
    pub beat_start: i128,
    pub beat_span: u64,
    pub pitch: crate::midi_pitch_viewport::PitchViewport,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NoteGeometry {
    pub active: bool,
    pub id: NoteId,
    pub start: u64,
    pub duration: u64,
    pub pitch: u8,
    pub channel: u8,
    pub velocity: u8,
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub leading_edge_visible: bool,
    pub trailing_edge_visible: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct InsertGeometry {
    pub x: f32,
    pub y: f32,
    pub width: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HitCycle {
    pub(super) key: SceneKey,
    pub(super) row: u8,
    pub(super) x_cell: u32,
    pub(super) note: NoteId,
}

/// A passive target shares click/resize geometry without advancing click cycling.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NoteHover {
    pub(super) key: SceneKey,
    pub note: NoteId,
    pub kind: crate::midi_drag::HitKind,
}

pub(super) fn geometry(
    key: SceneKey,
    id: NoteId,
    start: u64,
    duration: u64,
    pitch: u8,
    channel: u8,
    velocity: u8,
) -> Option<NoteGeometry> {
    let rect = insert_geometry(key, start, duration, pitch)?;
    Some(NoteGeometry {
        id,
        active: true,
        start,
        duration,
        pitch,
        channel,
        velocity,
        x: rect.x,
        y: rect.y,
        width: rect.width,
        leading_edge_visible: i128::from(start) >= key.beat_start,
        trailing_edge_visible: i128::from(start).checked_add(i128::from(duration))?
            <= key.beat_start.checked_add(i128::from(key.beat_span))?,
    })
}

pub(super) fn insert_geometry(
    key: SceneKey,
    start: u64,
    duration: u64,
    pitch: u8,
) -> Option<InsertGeometry> {
    let view_end = key.beat_start.checked_add(i128::from(key.beat_span))?;
    let start = i128::from(start);
    let end = start.checked_add(i128::from(duration))?;
    if key.beat_span == 0
        || key.beat_start != clamp_start(key.beat_start, key.beat_span)
        || duration == 0
        || end <= key.beat_start
        || start >= view_end
    {
        return None;
    }
    let y = key.pitch.note_top(pitch)?;
    let visible_start = start.max(key.beat_start);
    let visible_end = end.min(view_end);
    Some(InsertGeometry {
        x: ((visible_start - key.beat_start) as f64 / key.beat_span as f64) as f32,
        y,
        width: ((visible_end - visible_start) as f64 / key.beat_span as f64) as f32,
    })
}

#[cfg(test)]
mod tests {
    use super::{SceneKey, insert_geometry};
    use hex_project::{BeatTime, Command, Created, Editor, Project};

    #[test]
    fn insert_geometry_rejects_unrepresentable_endpoints_and_zero_duration() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 1).unwrap();
        let Created::Track(track) = editor
            .execute(Command::from(hex_project::MidiCommand::AddMidiTrack {
                name: "instrument".into(),
            }))
            .unwrap()
        else {
            panic!("track expected")
        };
        let Created::Clip(clip) = editor
            .execute(Command::from(hex_project::MidiCommand::PlaceMidiClip {
                track,
                start: BeatTime::ZERO,
                length: BeatTime::from_quarters(4).unwrap(),
            }))
            .unwrap()
        else {
            panic!("clip expected")
        };
        let beat = BeatTime::ONE.raw();
        let mut k = SceneKey {
            generation: 1,
            revision: 1,
            clip,
            beat_start: 0,
            beat_span: 4 * beat,
            pitch: crate::midi_pitch_viewport::PitchViewport::from_rows(48, 24).unwrap(),
        };
        assert!(insert_geometry(k, 0, 0, 60).is_none());
        assert!(insert_geometry(k, 0, beat, 60).is_some());
        k.beat_start = i128::from(u64::MAX);
        assert!(insert_geometry(k, 0, beat, 60).is_none());
    }
}
