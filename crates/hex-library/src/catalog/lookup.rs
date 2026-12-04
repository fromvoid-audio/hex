//! Ranked candidate lookup for missing project media.
//!
//! This is the narrow contract relinking consumes; the catalog stays a derived,
//! replaceable index and never decides that a candidate is the right file. Callers
//! confirm candidates (for example by decoded frame count and rate) before use.
use super::{Fingerprint, SampleCatalog};
use std::{
    collections::BinaryHeap,
    ffi::OsStr,
    path::{Path, PathBuf},
};

/// Maximum candidates returned for one missing file.
pub const MAX_CANDIDATES: usize = 32;

/// What is known about a missing file. Only the file name is required.
#[derive(Clone, Copy, Debug)]
pub struct MissingSample<'a> {
    pub file_name: &'a OsStr,
    pub size: Option<u64>,
    pub fingerprint: Option<Fingerprint>,
}

impl<'a> MissingSample<'a> {
    /// A lookup by the missing path's file name alone.
    pub fn named(path: &'a Path) -> Option<Self> {
        Some(Self {
            file_name: path.file_name()?,
            size: None,
            fingerprint: None,
        })
    }
}

/// Why a candidate matched, strongest first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum MatchKind {
    /// Same content fingerprint, whatever the name.
    Fingerprint,
    /// Same file name (ignoring case) and byte size.
    NameAndSize,
    /// Same file name (ignoring case).
    Name,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CatalogMatch {
    pub path: PathBuf,
    pub kind: MatchKind,
}

fn retain_candidate<T: Ord>(matches: &mut BinaryHeap<T>, candidate: T) {
    if matches.len() < MAX_CANDIDATES {
        matches.push(candidate);
    } else if let Some(mut worst) = matches.peek_mut()
        && candidate < *worst
    {
        *worst = candidate;
    }
}

impl SampleCatalog {
    /// Return the first native paths in path order that pass the project's
    /// ASCII case-insensitive relink name check. Apply the check before the
    /// candidate limit so rejected names cannot displace an eligible file.
    pub fn relink_paths_by_name(&self, name: &OsStr) -> Vec<PathBuf> {
        let mut matches = BinaryHeap::new();
        let mut entries = self.entries.as_slice();
        if entries.len() > MAX_CANDIDATES {
            // The catalog sorts by folded display name first. Narrow the scan,
            // then check native filenames within that group, including lossy ties.
            let folded = name.to_string_lossy().to_lowercase();
            let start = entries.partition_point(|entry| entry.name.to_lowercase() < folded);
            let tail = &entries[start..];
            let end = tail.partition_point(|entry| entry.name.to_lowercase() == folded);
            entries = &tail[..end];
        }
        for entry in entries {
            if entry
                .path
                .file_name()
                .is_some_and(|candidate| candidate.eq_ignore_ascii_case(name))
            {
                retain_candidate(&mut matches, entry.path.as_path());
            }
        }
        matches
            .into_sorted_vec()
            .into_iter()
            .map(Path::to_owned)
            .collect()
    }

    /// Rank catalog entries for a missing file: fingerprint, then name + size,
    /// then name. Ties keep native path order. Bounded to [`MAX_CANDIDATES`]; an
    /// empty file name matches nothing.
    pub fn find_candidates(&self, missing: &MissingSample<'_>) -> Vec<CatalogMatch> {
        if missing.file_name.is_empty() {
            return Vec::new();
        }
        let wanted = missing.file_name.to_str().map(str::to_lowercase);
        let matches_name = |path: &Path| {
            path.file_name()
                .is_some_and(|name| match (name.to_str(), wanted.as_deref()) {
                    (Some(name), Some(wanted)) if name.is_ascii() => {
                        name.eq_ignore_ascii_case(wanted)
                    }
                    (Some(name), Some(wanted)) => name.to_lowercase() == wanted,
                    _ => name.eq_ignore_ascii_case(missing.file_name),
                })
        };
        let mut matches = BinaryHeap::new();
        for entry in &self.entries {
            let record = if missing.fingerprint.is_some() || missing.size.is_some() {
                self.records.get(&entry.path)
            } else {
                None
            };
            let size = record.map(|record| record.size);
            let fingerprint_match = missing
                .fingerprint
                .is_some_and(|wanted| record.and_then(|r| r.fingerprint) == Some(wanted))
                && missing.size.is_none_or(|wanted| size == Some(wanted));
            let kind = if fingerprint_match {
                MatchKind::Fingerprint
            } else if !matches_name(&entry.path) {
                continue;
            } else if missing.size.is_some() && missing.size == size {
                MatchKind::NameAndSize
            } else {
                MatchKind::Name
            };
            retain_candidate(&mut matches, (kind, entry.path.as_path()));
        }
        matches
            .into_sorted_vec()
            .into_iter()
            .map(|(kind, path)| CatalogMatch {
                kind,
                path: path.to_owned(),
            })
            .collect()
    }
}
