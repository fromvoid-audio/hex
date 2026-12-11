//! Track name origin: automatic (hex-generated) versus user-set names.
//!
//! A track name is *automatic* when hex chose it: the model-owned default
//! `track N` from [`Command::InsertDefaultTrack`], or a device-derived name from
//! [`Command::InsertDefaultTrackWithDevice`],
//! [`Command::InsertDefaultTrackWithDeviceAndGain`], and [`Command::LoadInstrument`].
//! Every other creation path stores its caller-supplied name as user-set, and
//! [`Command::RenameTrack`] always makes a name user-set, even when the new text
//! equals the previous automatic one. Origin is an explicit stored flag; names
//! are never pattern-matched, so a user's deliberate `track 3` stays put.
//!
//! Loading a browser instrument (filling the empty slot or replacing the
//! current instrument) renames an automatic-named track to the instrument's
//! display name in the same history edit, so one Undo restores both. The name
//! stays automatic afterwards, so a later instrument load renames it again,
//! following the device only while the name remains device-derived.
//! Effects never rename, and removing an instrument keeps the
//! current name. New, pasted and renamed tracks and returns share one
//! case-insensitive namespace. Name collisions receive a numeric suffix.
//! Pasted tracks preserve their origin flag.

use crate::{Command, Created, DeviceId, Invalid, Project, RoutingOwner, TrackDeviceSlot, TrackId};
use std::collections::HashSet;

impl Project {
    pub(crate) fn track_name_keys(&self, except: Option<RoutingOwner>) -> HashSet<String> {
        self.tracks
            .iter()
            .filter(|track| except != Some(RoutingOwner::Track(track.id())))
            .map(|track| track.name())
            .chain(
                self.returns
                    .iter()
                    .filter(|track| except != Some(RoutingOwner::Return(track.id())))
                    .map(|track| track.name()),
            )
            .map(str::to_lowercase)
            .collect()
    }

    pub(crate) fn allocate_track_name(&self, name: String, except: Option<RoutingOwner>) -> String {
        unique_track_name(&name, &mut self.track_name_keys(except))
    }

    /// Keep the first use of each saved name. Reserve all original names so
    /// numbering earlier duplicates never renames an unrelated track later.
    pub(crate) fn resolve_saved_track_names(&mut self) {
        let mut reserved = self.track_name_keys(None);
        if reserved.len() == self.tracks.len() + self.returns.len() {
            return;
        }
        let mut seen = HashSet::new();
        for name in self
            .tracks
            .iter_mut()
            .map(|track| &mut track.name)
            .chain(self.returns.iter_mut().map(|track| &mut track.name))
        {
            if !seen.insert(name.to_lowercase()) {
                *name = unique_track_name(name, &mut reserved);
            }
        }
    }

    /// The automatic label for the next empty track after any still-pending births,
    /// skipping any existing track names that would collide case-insensitively.
    pub fn next_default_track_name(&self, pending_tracks: usize) -> String {
        let used = self.track_name_keys(None);
        let mut number = self.tracks.len().saturating_add(1);
        let mut remaining_skip = pending_tracks;
        loop {
            let candidate = format!("track {number}");
            if !used.contains(&candidate) {
                if remaining_skip == 0 {
                    return candidate;
                }
                remaining_skip -= 1;
            }
            number = number.saturating_add(1);
        }
    }
}

fn split_trailing_space_number(name: &str) -> Option<(&str, u64, usize)> {
    let (stem, suffix) = name.rsplit_once(' ')?;
    if stem.trim().is_empty() || suffix.is_empty() || !suffix.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let number = suffix.parse::<u64>().ok()?;
    let pad_width = if suffix.len() > 1 && suffix.starts_with('0') {
        suffix.len()
    } else {
        0
    };
    Some((stem, number, pad_width))
}

fn format_numbered_track_name(stem: &str, number: u128, pad_width: usize) -> String {
    let suffix = if pad_width > 0 {
        format!(" {number:0pad_width$}")
    } else {
        format!(" {number}")
    };
    let max_stem_bytes = crate::MAX_NAME_BYTES.saturating_sub(suffix.len());
    let truncated_stem = if stem.len() <= max_stem_bytes {
        stem
    } else {
        let mut end = max_stem_bytes;
        while end > 0 && !stem.is_char_boundary(end) {
            end -= 1;
        }
        stem[..end].trim_end()
    };
    if truncated_stem.is_empty() {
        format!("track{suffix}")
    } else {
        format!("{truncated_stem}{suffix}")
    }
}

/// Produce a track name that does not collide case-insensitively with any name
/// in `used_lowercase`, inserting the chosen lowercased name into `used_lowercase`.
///
/// - When `source` is not in `used_lowercase` (for example after Cut + Paste),
///   returns `source` unchanged.
/// - When `source` ends with a space-separated number (e.g. `track 6` or `pad 01`),
///   increments that number until unused (preserving zero-padding when present).
/// - Otherwise appends ` 2`, ` 3`, ... so non-numbered or model-number names
///   like `Bass`, `FM4`, or `TR-808` become `Bass 2`, `FM4 2`, `TR-808 2`.
pub(crate) fn unique_track_name(source: &str, used_lowercase: &mut HashSet<String>) -> String {
    let source_lower = source.to_lowercase();
    if !used_lowercase.contains(&source_lower) {
        used_lowercase.insert(source_lower);
        return source.to_owned();
    }
    let trimmed = source.trim_end();
    let (stem, mut number, pad_width) = match split_trailing_space_number(trimmed) {
        Some((stem, current, pad_width)) => (stem, u128::from(current) + 1, pad_width),
        None => (trimmed, 2, 0),
    };
    loop {
        let candidate = format_numbered_track_name(stem, number, pad_width);
        let lower = candidate.to_lowercase();
        if !used_lowercase.contains(&lower) {
            used_lowercase.insert(lower);
            return candidate;
        }
        number += 1;
    }
}

pub(crate) fn insert_default_track(
    project: &mut Project,
    before_track: Option<TrackId>,
) -> Result<TrackId, Invalid> {
    let name = project.next_default_track_name(0);
    let track = crate::edit::insert_track_before(project, name, before_track)?;
    project.track_mut(track)?.automatic_name = true;
    Ok(track)
}

pub(crate) fn insert_default_track_with_device(
    project: &mut Project,
    before_track: Option<TrackId>,
    slot: TrackDeviceSlot,
    state: hex_lattice_contract::NativeDeviceState,
    device_name: String,
) -> Result<Created, Invalid> {
    crate::edit::name_valid(&device_name)?;
    let name = match slot {
        TrackDeviceSlot::Instrument => device_name,
        TrackDeviceSlot::Effect => project.next_default_track_name(0),
    };
    let created = project.apply(Command::from(crate::TrackCommand::InsertTrackWithDevice {
        name,
        before_track,
        slot,
        state,
    }))?;
    if let Created::Track(track) = created {
        project.track_mut(track)?.automatic_name = true;
    }
    Ok(created)
}

pub(crate) fn load_instrument(
    project: &mut Project,
    track: TrackId,
    replacing: Option<DeviceId>,
    state: hex_lattice_contract::NativeDeviceState,
    device_name: String,
) -> Result<Created, Invalid> {
    crate::edit::name_valid(&device_name)?;
    let target = project
        .track(track)
        .ok_or(Invalid("track no longer exists"))?;
    let automatic_name = target.automatic_name;
    let current = target.instrument().map(crate::Device::id);
    if current != replacing {
        return Err(Invalid("instrument replacement target changed"));
    }
    let created = match replacing {
        Some(device) => project.apply(Command::from(crate::DeviceCommand::ReplaceDeviceState {
            device,
            state,
        }))?,
        None => project.apply(Command::from(crate::DeviceCommand::InsertInstrument {
            track,
            state,
        }))?,
    };
    if automatic_name {
        let name = project.allocate_track_name(device_name, Some(RoutingOwner::Track(track)));
        project.track_mut(track)?.name = name;
    }
    Ok(created)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Editor;

    #[test]
    fn track_names_are_unique_across_edits_and_reopening() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
        let Created::Track(first) = editor
            .execute(Command::from(crate::TrackCommand::AddTrack {
                name: "Lead".into(),
            }))
            .unwrap()
        else {
            panic!("track expected")
        };
        let Created::Track(second) = editor
            .execute(Command::from(crate::TrackCommand::AddTrack {
                name: "lead".into(),
            }))
            .unwrap()
        else {
            panic!("track expected")
        };
        let Created::ReturnTrack(bus) = editor
            .execute(Command::from(crate::TrackCommand::AddReturnTrack {
                name: "Lead".into(),
            }))
            .unwrap()
        else {
            panic!("return expected")
        };
        assert_eq!(editor.project().track(second).unwrap().name(), "lead 2");
        assert_eq!(editor.project().return_tracks()[0].name(), "Lead 3");

        editor
            .execute(Command::from(crate::TrackCommand::RenameTrack {
                track: second,
                name: "LEAD".into(),
            }))
            .unwrap();
        assert_eq!(editor.project().track(second).unwrap().name(), "LEAD 2");
        assert!(editor.undo());
        assert_eq!(editor.project().track(second).unwrap().name(), "lead 2");
        assert!(editor.redo());
        assert_eq!(editor.project().track(first).unwrap().name(), "Lead");
        assert_eq!(editor.project().track(second).unwrap().name(), "LEAD 2");

        let mut old = editor.project().snapshot();
        old.tracks[1].name = "lead".into();
        let reopened = Project::from_snapshot(old).unwrap();
        assert_eq!(reopened.track(second).unwrap().name(), "lead 2");
        assert_eq!(reopened.return_tracks()[0].id(), bus);
        assert_eq!(reopened.return_tracks()[0].name(), "Lead 3");
        assert_eq!(
            Project::from_snapshot(reopened.snapshot()).unwrap(),
            reopened
        );
    }

    #[test]
    fn default_track_names_increment_and_mark_automatic_origin() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
        assert_eq!(editor.project().next_default_track_name(0), "track 1");
        assert_eq!(editor.project().next_default_track_name(2), "track 3");

        let Created::Track(first) = editor
            .execute(Command::from(crate::TrackCommand::InsertDefaultTrack {
                before_track: None,
            }))
            .unwrap()
        else {
            panic!("track")
        };
        assert_eq!(editor.project().track(first).unwrap().name(), "track 1");
        assert!(editor.project().track(first).unwrap().automatic_name);
        assert_eq!(editor.project().next_default_track_name(0), "track 2");

        // Adding a track named "track 3" then deleting "track 1" must not let
        // next_default_track_name collide with the existing "track 3".
        editor
            .execute(Command::from(crate::TrackCommand::AddTrack {
                name: "track 3".into(),
            }))
            .unwrap();
        editor
            .execute(Command::from(crate::TrackCommand::AddTrack {
                name: "track 2".into(),
            }))
            .unwrap();
        editor
            .execute(Command::from(crate::TrackCommand::RemoveTrack(first)))
            .unwrap();
        assert_eq!(editor.project().next_default_track_name(0), "track 4");
    }

    #[test]
    fn unique_track_name_increments_trailing_numbers_and_preserves_model_names() {
        let mut used: HashSet<String> = ["track 1", "track 2", "track 6", "bass", "fm4", "tr-808"]
            .into_iter()
            .map(str::to_owned)
            .collect();

        // Non-colliding name (e.g. cut + paste) is kept verbatim.
        assert_eq!(unique_track_name("Lead", &mut used), "Lead");

        // Numbered tracks increment to the next unused number.
        assert_eq!(unique_track_name("track 6", &mut used), "track 7");
        assert_eq!(unique_track_name("track 6", &mut used), "track 8");
        assert_eq!(unique_track_name("track 1", &mut used), "track 3");

        // Unnumbered names append " 2", " 3", ... case-insensitively while keeping stem case.
        assert_eq!(unique_track_name("Bass", &mut used), "Bass 2");
        assert_eq!(unique_track_name("Bass", &mut used), "Bass 3");
        assert_eq!(unique_track_name("Bass 2", &mut used), "Bass 4");

        // Names with model numbers (no space separator) get " 2" rather than incrementing "4" -> "5".
        assert_eq!(unique_track_name("FM4", &mut used), "FM4 2");
        assert_eq!(unique_track_name("TR-808", &mut used), "TR-808 2");

        // Zero-padded suffixes preserve padding width.
        used.insert("pad 01".into());
        assert_eq!(unique_track_name("pad 01", &mut used), "pad 02");
        assert_eq!(unique_track_name("pad 01", &mut used), "pad 03");

        // Near-MAX_NAME_BYTES UTF-8 names stay valid and within byte limit.
        let long_name = "é".repeat(crate::MAX_NAME_BYTES / 2);
        used.insert(long_name.to_lowercase());
        let unique_long = unique_track_name(&long_name, &mut used);
        assert!(unique_long.len() <= crate::MAX_NAME_BYTES);
        assert!(unique_long.ends_with(" 2"));
        assert!(crate::edit::name_valid(&unique_long).is_ok());
    }
}
