//! Select an eligible audio entry by rank in the current filtered projection.
use hex_library::{EntryKind, LibraryEntry};
use std::path::Path;

pub(super) fn audio_index(entries: &[LibraryEntry], rank: usize) -> Option<usize> {
    entries
        .iter()
        .enumerate()
        .filter(|(_, entry)| entry.kind == EntryKind::WaveAudio)
        .nth(rank)
        .map(|(index, _)| index)
}

/// Counts audio entries eligible for random selection, excluding `exclude` when
/// at least one other audio entry exists so repeated picks avoid immediate repeats.
pub(super) fn audio_count_excluding(entries: &[LibraryEntry], exclude: Option<&Path>) -> usize {
    let total = entries
        .iter()
        .filter(|entry| entry.kind == EntryKind::WaveAudio)
        .count();
    if total <= 1 {
        return total;
    }
    let excluded = exclude.is_some_and(|path| {
        entries
            .iter()
            .any(|entry| entry.kind == EntryKind::WaveAudio && entry.path == path)
    });
    total - usize::from(excluded)
}

/// Returns the index of the `rank`-th eligible audio entry matching [`audio_count_excluding`].
pub(super) fn audio_index_excluding(
    entries: &[LibraryEntry],
    exclude: Option<&Path>,
    rank: usize,
) -> Option<usize> {
    let total = entries
        .iter()
        .filter(|entry| entry.kind == EntryKind::WaveAudio)
        .count();
    if total <= 1 {
        return audio_index(entries, rank);
    }
    entries
        .iter()
        .enumerate()
        .filter(|(_, entry)| {
            entry.kind == EntryKind::WaveAudio && exclude != Some(entry.path.as_path())
        })
        .nth(rank)
        .map(|(index, _)| index)
}

#[cfg(all(test, feature = "ui-unit-tier"))]
mod tests {
    use super::{audio_count_excluding, audio_index, audio_index_excluding};
    use hex_library::{EntryKind, LibraryEntry};
    use std::path::{Path, PathBuf};

    #[test]
    fn audio_rank_uses_the_filtered_projection_and_excludes_other_kinds() {
        let entries: Vec<_> = [
            EntryKind::Directory,
            EntryKind::WaveAudio,
            EntryKind::Project,
            EntryKind::WaveAudio,
        ]
        .into_iter()
        .enumerate()
        .map(|(i, kind)| LibraryEntry {
            name: i.to_string(),
            path: PathBuf::from(i.to_string()),
            kind,
        })
        .collect();
        assert_eq!(audio_index(&entries, 0), Some(1));
        assert_eq!(audio_index(&entries, 1), Some(3));
        assert_eq!(audio_index(&entries, 2), None);
        assert_eq!(audio_index(&entries[2..], 0), Some(1));
        assert_eq!(audio_index(&entries[..1], 0), None);
        assert_eq!(audio_index(&[], 0), None);
    }

    #[test]
    fn audio_rank_excluding_avoids_immediate_repeats_when_multiple_exist() {
        let entries: Vec<_> = [
            EntryKind::Directory,
            EntryKind::WaveAudio,
            EntryKind::Project,
            EntryKind::WaveAudio,
            EntryKind::WaveAudio,
        ]
        .into_iter()
        .enumerate()
        .map(|(i, kind)| LibraryEntry {
            name: i.to_string(),
            path: PathBuf::from(i.to_string()),
            kind,
        })
        .collect();
        assert_eq!(audio_count_excluding(&entries, Some(Path::new("3"))), 2);
        assert_eq!(
            audio_index_excluding(&entries, Some(Path::new("3")), 0),
            Some(1)
        );
        assert_eq!(
            audio_index_excluding(&entries, Some(Path::new("3")), 1),
            Some(4)
        );
        assert_eq!(
            audio_index_excluding(&entries, Some(Path::new("3")), 2),
            None
        );
        // Single-entry projections still allow re-auditioning the sole sample.
        assert_eq!(
            audio_count_excluding(&entries[..2], Some(Path::new("1"))),
            1
        );
        assert_eq!(
            audio_index_excluding(&entries[..2], Some(Path::new("1")), 0),
            Some(1)
        );
        assert_eq!(audio_count_excluding(&[], Some(Path::new("1"))), 0);
        assert_eq!(audio_index_excluding(&[], Some(Path::new("1")), 0), None);
    }
}
