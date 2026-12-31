//! Clip labels are canonical metadata, independent of source and placement.
use crate::{ClipId, Created, Invalid, Project, SessionCellContent};

/// Placeholder persisted for an Arrangement audio clip without an authored label.
pub(crate) const DEFAULT_AUDIO_CLIP_NAME: &str = "clip";

/// Validated filename stem for audio clip/Console track labels, or `None` when absent/empty.
pub fn audio_file_stem(path: &std::path::Path) -> Option<String> {
    let raw = path.file_stem()?.to_string_lossy();
    let cleaned: String = raw.chars().filter(|ch| !ch.is_control()).collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        return None;
    }
    let end = trimmed.floor_char_boundary(crate::MAX_NAME_BYTES);
    let bounded = trimmed[..end].trim();
    (!bounded.is_empty()).then(|| bounded.to_owned())
}

/// Choose a name once at import or placement. Relinking never renames a clip.
pub fn imported_clip_name(path: &std::path::Path) -> String {
    audio_file_stem(path).unwrap_or_else(|| DEFAULT_AUDIO_CLIP_NAME.into())
}

/// Keep the filename on the clip. For a new track omit padded library
/// indices, preserving model numbers, note names and unpadded tempo values.
pub fn sample_track_name(project: &Project, path: Option<&std::path::Path>) -> String {
    let Some(stem) = path.and_then(audio_file_stem) else {
        return project.next_default_track_name(0);
    };
    let separator = [' ', '_', '-'];
    let index = |part: &str| {
        part.len() >= 2 && part.starts_with('0') && part.bytes().all(|b| b.is_ascii_digit())
    };
    let mut name = stem.as_str();
    if let Some((prefix, rest)) = name.split_once(separator)
        && index(prefix)
    {
        name = rest.trim_start_matches(separator);
    }
    if let Some((rest, suffix)) = name.rsplit_once([' ', '_'])
        && index(suffix)
    {
        name = rest.trim_end_matches(separator);
    }
    let label = name
        .split('_')
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    if label.trim().is_empty() { stem } else { label }
}

impl Project {
    pub fn clip_name(&self, id: ClipId) -> Option<&str> {
        self.clip(id)
            .map(|c| c.name())
            .or_else(|| self.midi_clip(id).map(|c| c.name()))
            .or_else(|| self.session_audio_clip(id).map(|c| c.name()))
            .or_else(|| self.session_midi_clip(id).map(|c| c.name()))
    }
}
pub(crate) fn rename(project: &mut Project, id: ClipId, name: String) -> Result<Created, Invalid> {
    crate::edit::name_valid(&name)?;
    for track in &mut project.tracks {
        if let Some(clip) = track.audio_clip_mut(id) {
            clip.name = name.into();
            return Ok(Created::None);
        }
        if let Some(clip) = track.midi_clip_mut(id) {
            clip.name = name.into();
            return Ok(Created::None);
        }
    }
    for cell in &mut project.session.cells {
        match &mut cell.content {
            SessionCellContent::Audio(c) if c.id() == id => {
                c.body_mut().name = name.into();
                return Ok(Created::None);
            }
            SessionCellContent::Midi(c) if c.id == id => {
                c.name = name.into();
                return Ok(Created::None);
            }
            _ => {}
        }
    }
    Err(Invalid("clip no longer exists"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{BeatTime, Command, Editor};

    #[test]
    fn rename_updates_clip_name_and_rejects_blank_or_missing_clip() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
        let Created::Track(track) = editor
            .execute(Command::from(crate::TrackCommand::AddTrack {
                name: "m".into(),
            }))
            .unwrap()
        else {
            panic!("track")
        };
        let Created::Clip(clip) = editor
            .execute(Command::from(crate::MidiCommand::PlaceMidiClip {
                track,
                start: BeatTime::ZERO,
                length: BeatTime::from_quarters(4).unwrap(),
            }))
            .unwrap()
        else {
            panic!("clip")
        };
        editor
            .execute(Command::from(crate::ClipCommand::RenameClip {
                clip,
                name: "lead".into(),
            }))
            .unwrap();
        assert_eq!(editor.project().clip_name(clip), Some("lead"));
        assert!(
            editor
                .execute(Command::from(crate::ClipCommand::RenameClip {
                    clip,
                    name: "   ".into(),
                }))
                .is_err()
        );
        assert!(
            editor
                .execute(Command::from(crate::ClipCommand::RenameClip {
                    clip: ClipId(999),
                    name: "other".into(),
                }))
                .is_err()
        );
    }

    #[test]
    fn rename_preserves_cow_sharing_on_untouched_tracks() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
        let Created::Track(first) = editor
            .execute(Command::from(crate::TrackCommand::AddTrack {
                name: "first".into(),
            }))
            .unwrap()
        else {
            panic!("track")
        };
        let Created::Track(second) = editor
            .execute(Command::from(crate::TrackCommand::AddTrack {
                name: "second".into(),
            }))
            .unwrap()
        else {
            panic!("track")
        };
        let Created::Clip(clip) = editor
            .execute(Command::from(crate::MidiCommand::PlaceMidiClip {
                track: second,
                start: BeatTime::ZERO,
                length: BeatTime::from_quarters(4).unwrap(),
            }))
            .unwrap()
        else {
            panic!("clip")
        };
        let before = editor.project_arc();
        editor
            .execute(Command::from(crate::ClipCommand::RenameClip {
                clip,
                name: "bass".into(),
            }))
            .unwrap();
        let after = editor.project_arc();
        assert!(
            before
                .track(first)
                .unwrap()
                .ptr_eq(after.track(first).unwrap())
        );
        assert!(
            !before
                .track(second)
                .unwrap()
                .ptr_eq(after.track(second).unwrap())
        );
        assert_eq!(after.clip_name(clip), Some("bass"));
    }
}
